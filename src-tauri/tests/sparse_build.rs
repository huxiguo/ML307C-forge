//! Android sparse 构建 + resparse（`crate::sparse`）的集成测试。
//!
//! 覆盖：
//! - 精确字节布局（3 块 FILL/RAW/FILL 的文件头、chunk 头、载荷逐字节比对）；
//! - 相邻块合并（同值 FILL 合并、RAW 合并、跨类型不合并、非相邻 FILL 不合并）；
//! - 非 4096 倍数长度：残块一律 RAW、末尾补零、`total_blks = ceil(len/4096)`；
//! - 空镜像 / 1 字节 / 4095 / 4096 / 4097 / 8192+100 等边界；
//! - 真实夹具（来自 `.probe/pkg` 的 partition.bin、bootloader.ubi、ReliableData.bin、
//!   updater.bin、fwcerts.bin、apn.bin）的 sparse 字节数与参考 trace 的 KB 对齐；
//! - cp.bin / dsp.bin（`.probe/pkg` 存在则用真实字节，否则生成同尺寸合成数据）
//!   在 max-download-size = 1,835,008 下的切块数、chunk 上限、重建；
//! - 参考 trace 的 3 块场景（964 块旧包 cp）：1/3 1788 KB、2/3 1788 KB、3/3 280 KB；
//! - 1/8 规则：200 KB @ 65536 的拆分、触发「不拆分」与触发「拆分」的混合镜像；
//! - max-download-size 边界：`<= 0x1067` 报错、`0x1068` 可容纳最小 sparse 文件、
//!   超 1 GiB 钳制、极小上限下不产生空 chunk / 超限 chunk；
//! - 路径 API 与字节 API 一致性、错误路径。
//!
//! 所有测试都通过 [`verify_chunks`] 做统一的严格校验：
//! - 每个 chunk 都是合法、独立、完整覆盖 `total_blks` 的 sparse 文件，且字节数 <= 上限；
//! - 每个块在全部 chunk 中恰好被一个 chunk 以 RAW/FILL 写入（无重复/冲突/遗漏）；
//! - 全部 chunk 的并集重建结果 == 原镜像按 4096 补零后的字节；
//! - RAW/FILL/DONT_CARE 块数记账一致；空镜像与任何 chunk 都不含空 chunk。

use std::path::PathBuf;

use gb05_forge_lib::sparse::{
    BLOCK_SIZE, CHUNK_CRC32, CHUNK_DONT_CARE, CHUNK_FILL, CHUNK_HEADER_SIZE, CHUNK_RAW,
    CRC_CHUNK_SIZE, ERR_TOO_SMALL, FILL_CHUNK_SIZE, MAX_RESPARSE_LEN, MIN_MAX_DOWNLOAD_SIZE,
    SPARSE_HEADER_SIZE, SPARSE_MAGIC, build_sparse_chunks, build_sparse_chunks_from_path,
    build_sparse_file,
};

/// 参考 trace（旧包）中设备上报的 `max-download-size`。
const TRACE_MAX_DOWNLOAD: u32 = 1_835_008;
/// `0x1067 + 1`：厂商允许的最小上限（`0x1068 = 4200`）。
const MIN_ALLOWED_MAX: u32 = MIN_MAX_DOWNLOAD_SIZE + 1;

// ---------------------------------------------------------------------------
// 夹具与合成镜像
// ---------------------------------------------------------------------------

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn fixture_path(name: &str) -> PathBuf {
    manifest_dir()
        .join("tests")
        .join("fixtures")
        .join("sparse")
        .join(name)
}

/// 读取 `tests/fixtures/sparse/` 下的真实镜像夹具（来自 `.probe/pkg`）。
fn fixture(name: &str) -> Vec<u8> {
    let path = fixture_path(name);
    std::fs::read(&path).unwrap_or_else(|err| panic!("读取夹具 {} 失败：{err}", path.display()))
}

/// 读取 `.probe/pkg/<name>`；不存在时返回 `None`（调用方回退到同尺寸合成数据）。
fn probe_pkg(name: &str) -> Option<Vec<u8>> {
    let path = manifest_dir()
        .parent()?
        .join(".probe")
        .join("pkg")
        .join(name);
    match std::fs::read(&path) {
        Ok(bytes) => Some(bytes),
        Err(_) => {
            eprintln!(
                "跳过真实镜像 {name}（{} 不存在），改用同尺寸合成数据",
                path.display()
            );
            None
        }
    }
}

/// 4096 字节、保证不是 FILL 的 RAW 块（内容随 `seed` 变化）。
fn raw_block(seed: u32) -> Vec<u8> {
    let mut block = Vec::with_capacity(BLOCK_SIZE);
    let mut x = seed.wrapping_mul(0x9E37_79B9).wrapping_add(0x1234_5678);
    for i in 0..BLOCK_SIZE {
        x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        block.push(((x >> 24) as u8).wrapping_add(i as u8));
    }
    // 强制 word0 的 4 个字节不全相同 → 不可能是「1024 个相同 u32」的 FILL 块。
    block[0] = (seed & 0xFF) as u8;
    block[1] = ((seed >> 8) & 0xFF) as u8;
    block[2] = 0xAA;
    block[3] = 0x55;
    block
}

/// `blocks` 个 FILL 块（每块 1024 个 LE `value`）。
fn fill_bytes(value: u32, blocks: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(blocks * BLOCK_SIZE);
    let unit = value.to_le_bytes();
    for _ in 0..blocks * (BLOCK_SIZE / 4) {
        out.extend_from_slice(&unit);
    }
    out
}

/// 生成长度为 `len` 的合成镜像：完整块均为非 FILL 的 RAW 块，末尾残块为 RAW 前缀。
fn synth_raw_image(len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len);
    let mut block_index = 0u32;
    while out.len() < len {
        let take = (len - out.len()).min(BLOCK_SIZE);
        let mut block = raw_block(block_index);
        block.truncate(take);
        out.extend_from_slice(&block);
        block_index += 1;
    }
    out
}

/// cp.bin：`.probe/pkg` 存在则用真实字节（3,231,744 B），否则合成同尺寸纯 RAW 镜像。
fn cp_bin() -> Vec<u8> {
    match probe_pkg("cp.bin") {
        Some(bytes) => {
            assert_eq!(bytes.len(), 3_231_744, "cp.bin 夹具尺寸与预期不符");
            bytes
        }
        None => synth_raw_image(3_231_744),
    }
}

/// dsp.bin：`.probe/pkg` 存在则用真实字节（995,658 B），否则合成同尺寸纯 RAW 镜像。
fn dsp_bin() -> Vec<u8> {
    match probe_pkg("dsp.bin") {
        Some(bytes) => {
            assert_eq!(bytes.len(), 995_658, "dsp.bin 夹具尺寸与预期不符");
            bytes
        }
        None => synth_raw_image(995_658),
    }
}

// ---------------------------------------------------------------------------
// 严格 sparse 解析器（独立于被测实现，仅按 AOSP sparse 格式解析）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SparseHeader {
    magic: u32,
    major_version: u16,
    minor_version: u16,
    file_hdr_sz: u16,
    chunk_hdr_sz: u16,
    blk_sz: u32,
    total_blks: u32,
    total_chunks: u32,
    image_checksum: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ChunkKind {
    /// `payload.len() == blocks * 4096`
    Raw {
        payload: Vec<u8>,
    },
    Fill {
        value: u32,
    },
    DontCare,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedChunk {
    kind: ChunkKind,
    start_block: u32,
    blocks: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedSparse {
    header: SparseHeader,
    chunks: Vec<ParsedChunk>,
}

fn le_u16(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

fn le_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

/// 严格解析一个 sparse 文件：校验魔数/版本/头长度/块大小/checksum/各 chunk 的
/// `total_sz` 与载荷长度/`chunk_sz > 0`/块数合计 == `total_blks`/无尾部多余字节。
fn parse_sparse(bytes: &[u8]) -> ParsedSparse {
    assert!(
        bytes.len() >= SPARSE_HEADER_SIZE + CRC_CHUNK_SIZE,
        "厂商 sparse 文件至少 52 字节，实际 {}",
        bytes.len()
    );
    let header = SparseHeader {
        magic: le_u32(bytes, 0),
        major_version: le_u16(bytes, 4),
        minor_version: le_u16(bytes, 6),
        file_hdr_sz: le_u16(bytes, 8),
        chunk_hdr_sz: le_u16(bytes, 10),
        blk_sz: le_u32(bytes, 12),
        total_blks: le_u32(bytes, 16),
        total_chunks: le_u32(bytes, 20),
        image_checksum: le_u32(bytes, 24),
    };
    assert_eq!(header.magic, SPARSE_MAGIC, "sparse 魔数");
    assert_eq!(header.major_version, 1, "major_version");
    assert_eq!(header.minor_version, 0, "minor_version");
    assert_eq!(header.file_hdr_sz, SPARSE_HEADER_SIZE as u16, "file_hdr_sz");
    assert_eq!(header.chunk_hdr_sz, CHUNK_HEADER_SIZE as u16, "chunk_hdr_sz");
    assert_eq!(header.blk_sz as usize, BLOCK_SIZE, "blk_sz");
    assert_eq!(
        header.image_checksum, 0,
        "image_checksum 应为 0（CRC32 在尾块中）"
    );
    assert_eq!(&bytes[28..32], &[0u8; 4], "文件头 4 字节填充");

    let mut offset = SPARSE_HEADER_SIZE;
    let mut start_block = 0u32;
    let mut chunks: Vec<ParsedChunk> = Vec::new();
    let mut crc = crc32fast::Hasher::new();
    let mut saw_crc = false;
    for index in 0..header.total_chunks {
        assert!(
            offset + CHUNK_HEADER_SIZE <= bytes.len(),
            "chunk {index} 头被截断：offset={offset}, len={}",
            bytes.len()
        );
        let chunk_type = le_u16(bytes, offset);
        let reserved = le_u16(bytes, offset + 2);
        let chunk_sz = le_u32(bytes, offset + 4);
        let total_sz = le_u32(bytes, offset + 8);
        assert_eq!(reserved, 0, "chunk {index} reserved1");
        assert_eq!(&bytes[offset + 12..offset + 16], &[0u8; 4], "chunk {index} 填充");
        assert!(!saw_crc, "chunk {index} 位于 CRC32 尾块之后");
        if chunk_type == CHUNK_CRC32 {
            assert_eq!(chunk_sz, 0, "CRC chunk_sz");
            assert_eq!(total_sz as usize, CRC_CHUNK_SIZE, "CRC total_sz");
            let body_end = offset + total_sz as usize;
            assert!(body_end <= bytes.len(), "CRC chunk 被截断");
            assert_eq!(le_u32(bytes, offset + 16), crc.clone().finalize(), "CRC32 值");
            assert_eq!(body_end, bytes.len(), "CRC32 必须位于文件末尾");
            saw_crc = true;
            offset = body_end;
            continue;
        }
        assert!(
            total_sz >= CHUNK_HEADER_SIZE as u32,
            "chunk {index} total_sz 过小：{total_sz}"
        );
        assert!(
            chunk_sz > 0,
            "chunk {index} chunk_sz 为 0（不应出现空 chunk）"
        );
        let body_start = offset + CHUNK_HEADER_SIZE;
        let body_end = offset + total_sz as usize;
        assert!(
            body_end <= bytes.len(),
            "chunk {index} 载荷被截断：body_end={body_end}, len={}",
            bytes.len()
        );
        let body = &bytes[body_start..body_end];
        let kind = match chunk_type {
            CHUNK_RAW => {
                assert_eq!(total_sz as usize, CHUNK_HEADER_SIZE + body.len());
                assert_eq!(
                    body.len(),
                    chunk_sz as usize * BLOCK_SIZE,
                    "chunk {index} RAW total_sz 与 chunk_sz 不一致"
                );
                ChunkKind::Raw {
                    payload: body.to_vec(),
                }
            }
            CHUNK_FILL => {
                assert_eq!(total_sz as usize, FILL_CHUNK_SIZE);
                assert_eq!(body.len(), 8, "chunk {index} FILL 体应为 8 字节");
                assert_eq!(&body[4..8], &[0u8; 4], "FILL 尾填充");
                let value = le_u32(body, 0);
                for _ in 0..chunk_sz as usize * (BLOCK_SIZE / 4) {
                    crc.update(&value.to_le_bytes());
                }
                ChunkKind::Fill {
                    value,
                }
            }
            CHUNK_DONT_CARE => {
                assert!(body.is_empty(), "chunk {index} DONT_CARE 不应有载荷");
                assert_eq!(total_sz as usize, CHUNK_HEADER_SIZE);
                ChunkKind::DontCare
            }
            other => panic!("chunk {index} 出现非预期类型 0x{other:04X}"),
        };
        if let ChunkKind::Raw { payload } = &kind {
            crc.update(payload);
        }
        chunks.push(ParsedChunk {
            kind,
            start_block,
            blocks: chunk_sz,
        });
        start_block = start_block
            .checked_add(chunk_sz)
            .expect("chunk 块数累加溢出 u32");
        offset = body_end;
    }
    assert!(saw_crc, "缺少厂商 CRC32 尾块");
    assert_eq!(offset, bytes.len(), "total_chunks 之后仍有尾部字节");
    assert_eq!(
        start_block, header.total_blks,
        "chunk_sz 合计应等于 total_blks"
    );
    ParsedSparse { header, chunks }
}

// ---------------------------------------------------------------------------
// 统一校验：chunk 上限、独立完整性、块归属唯一、并集重建、RAW/FILL/DONT_CARE 记账
// ---------------------------------------------------------------------------

/// chunk 内一条布局记录（按块空间顺序）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LayoutEntry {
    Raw { start: u32, blocks: u32 },
    Fill { start: u32, blocks: u32, value: u32 },
    DontCare { start: u32, blocks: u32 },
}

#[derive(Debug, Clone)]
struct ChunkReport {
    /// 该 chunk 的序列化字节数（也即 `download:<len>` 的长度）。
    file_len: usize,
    /// 厂商日志里的 KB 数：`file_len >> 10`。
    kb: usize,
    total_blks: u32,
    total_chunks: u32,
    raw_blocks: u32,
    fill_blocks: u32,
    dont_care_blocks: u32,
    layout: Vec<LayoutEntry>,
}

/// 对一组 chunk 做全部不变量校验，并返回每个 chunk 的统计/布局。
fn verify_chunks(image: &[u8], chunks: &[Vec<u8>], max_download_size: u32) -> Vec<ChunkReport> {
    assert!(!chunks.is_empty(), "至少应返回 1 个 chunk");
    let effective_max = max_download_size.min(MAX_RESPARSE_LEN) as usize;
    let aligned_len = image.len().div_ceil(BLOCK_SIZE) * BLOCK_SIZE;
    let total_blks = (aligned_len / BLOCK_SIZE) as u32;

    let mut expected = image.to_vec();
    expected.resize(aligned_len, 0);

    // 每个块被哪个 chunk 以 RAW/FILL 写入；重复/冲突立即失败。
    let mut owner: Vec<Option<usize>> = vec![None; total_blks as usize];
    let mut reconstructed = vec![0u8; aligned_len];
    let mut reports: Vec<ChunkReport> = Vec::with_capacity(chunks.len());

    for (chunk_index, bytes) in chunks.iter().enumerate() {
        assert!(
            bytes.len() <= max_download_size as usize,
            "chunk {}/{} 大小 {} 超过 max_download_size {}",
            chunk_index + 1,
            chunks.len(),
            bytes.len(),
            max_download_size
        );
        assert!(
            bytes.len() <= effective_max,
            "chunk {}/{} 大小 {} 超过钳制后的上限 {}",
            chunk_index + 1,
            chunks.len(),
            bytes.len(),
            effective_max
        );

        let parsed = parse_sparse(bytes);
        assert_eq!(
            parsed.header.total_blks,
            total_blks,
            "chunk {}/{} 的 total_blks 应为整张镜像的对齐块数",
            chunk_index + 1,
            chunks.len()
        );
        assert_eq!(
            parsed.header.total_chunks as usize,
            parsed.chunks.len() + 1,
            "chunk {}/{} header.total_chunks 应与实际 chunk 头数量一致",
            chunk_index + 1,
            chunks.len()
        );

        let mut report = ChunkReport {
            file_len: bytes.len(),
            kb: bytes.len() >> 10,
            total_blks: parsed.header.total_blks,
            total_chunks: parsed.header.total_chunks,
            raw_blocks: 0,
            fill_blocks: 0,
            dont_care_blocks: 0,
            layout: Vec::with_capacity(parsed.chunks.len()),
        };

        let mut covered_blocks = 0u32;
        for chunk in &parsed.chunks {
            covered_blocks += chunk.blocks;
            let start = chunk.start_block;
            match &chunk.kind {
                ChunkKind::DontCare => {
                    report.dont_care_blocks += chunk.blocks;
                    report.layout.push(LayoutEntry::DontCare {
                        start,
                        blocks: chunk.blocks,
                    });
                }
                ChunkKind::Fill { value } => {
                    report.fill_blocks += chunk.blocks;
                    report.layout.push(LayoutEntry::Fill {
                        start,
                        blocks: chunk.blocks,
                        value: *value,
                    });
                    let unit = value.to_le_bytes();
                    let block_bytes: Vec<u8> =
                        unit.iter().copied().cycle().take(BLOCK_SIZE).collect();
                    for block in start..start + chunk.blocks {
                        let bi = block as usize;
                        assert!(
                            owner[bi].is_none(),
                            "块 {block} 被 chunk {} 与 chunk {} 重复写入",
                            owner[bi].map(|c| c + 1).unwrap_or(0),
                            chunk_index + 1
                        );
                        owner[bi] = Some(chunk_index);
                        reconstructed[bi * BLOCK_SIZE..(bi + 1) * BLOCK_SIZE]
                            .copy_from_slice(&block_bytes);
                    }
                }
                ChunkKind::Raw { payload } => {
                    report.raw_blocks += chunk.blocks;
                    report.layout.push(LayoutEntry::Raw {
                        start,
                        blocks: chunk.blocks,
                    });
                    assert_eq!(
                        payload.len(),
                        chunk.blocks as usize * BLOCK_SIZE,
                        "RAW 载荷长度应为 blocks * 4096"
                    );
                    for (j, block) in (start..start + chunk.blocks).enumerate() {
                        let bi = block as usize;
                        assert!(
                            owner[bi].is_none(),
                            "块 {block} 被 chunk {} 与 chunk {} 重复写入",
                            owner[bi].map(|c| c + 1).unwrap_or(0),
                            chunk_index + 1
                        );
                        owner[bi] = Some(chunk_index);
                        reconstructed[bi * BLOCK_SIZE..(bi + 1) * BLOCK_SIZE]
                            .copy_from_slice(&payload[j * BLOCK_SIZE..(j + 1) * BLOCK_SIZE]);
                    }
                }
            }
        }
        assert_eq!(
            covered_blocks,
            total_blks,
            "chunk {}/{} 内 chunk_sz 之和应等于 total_blks（每个 chunk 独立覆盖整张镜像）",
            chunk_index + 1,
            chunks.len()
        );

        // DONT_CARE 只能出现在 chunk 的首/尾（块空间连续，无内部空洞）。
        for (pos, entry) in report.layout.iter().enumerate() {
            if matches!(entry, LayoutEntry::DontCare { .. }) {
                assert!(
                    pos == 0 || pos + 1 == report.layout.len(),
                    "chunk {}/{} 的 DONT_CARE 只能位于首/尾，实际布局 {:?}",
                    chunk_index + 1,
                    chunks.len(),
                    report.layout
                );
            }
        }

        // 非空镜像的每个 chunk 必须拥有至少一个 RAW/FILL 块（不产生空 chunk）。
        if total_blks > 0 {
            assert!(
                report.raw_blocks + report.fill_blocks > 0,
                "chunk {}/{} 不含任何 RAW/FILL 块（空 chunk）",
                chunk_index + 1,
                chunks.len()
            );
        }

        reports.push(report);
    }

    // 每个块恰好被一个 chunk 写入（无冲突、无遗漏）。
    for (block, slot) in owner.iter().enumerate() {
        assert!(
            slot.is_some(),
            "块 {block} 未被任何 chunk 以 RAW/FILL 写入（覆盖不完整）"
        );
    }
    assert_eq!(
        reconstructed, expected,
        "全部 chunk 的并集重建结果应与原镜像按 4096 补零后的字节完全一致"
    );

    // 记账：跨 chunk 实际写入块数 == total_blks；DONT_CARE 总块数 == total_blks*(n-1)。
    let written_total: u64 = reports
        .iter()
        .map(|r| (r.raw_blocks + r.fill_blocks) as u64)
        .sum();
    let dont_care_total: u64 = reports.iter().map(|r| r.dont_care_blocks as u64).sum();
    assert_eq!(
        written_total, total_blks as u64,
        "跨 chunk 的 RAW/FILL 块数之和应等于总块数"
    );
    assert_eq!(
        dont_care_total,
        total_blks as u64 * (chunks.len() as u64 - 1),
        "DONT_CARE 总块数应为 total_blks * (chunk 数 - 1)"
    );
    for report in &reports {
        assert_eq!(
            report.raw_blocks as u64 + report.fill_blocks as u64 + report.dont_care_blocks as u64,
            total_blks as u64,
            "单个 chunk 的 RAW+FILL+DONT_CARE 块数应等于 total_blks"
        );
    }

    reports
}

// ---------------------------------------------------------------------------
// 精确字节布局
// ---------------------------------------------------------------------------

#[test]
fn exact_layout_fill_raw_fill_three_blocks() {
    // 3 块：FILL(0x00000000) / RAW / FILL(0xFFFFFFFF)。
    let raw = raw_block(7);
    let mut image = Vec::new();
    image.extend_from_slice(&fill_bytes(0x0000_0000, 1));
    image.extend_from_slice(&raw);
    image.extend_from_slice(&fill_bytes(0xFFFF_FFFF, 1));
    assert_eq!(image.len(), 3 * BLOCK_SIZE);

    let chunks = build_sparse_chunks(&image, TRACE_MAX_DOWNLOAD).expect("构建 sparse 分块失败");
    assert_eq!(chunks.len(), 1);
    let chunk = &chunks[0];

    // 逐字节构造期望布局（厂商 32 字节文件头 + FILL + RAW + FILL + CRC32）。
    let mut expected = Vec::new();
    // 厂商 sparse_header_t（全小端）
    expected.extend_from_slice(&0xED26_FF3Au32.to_le_bytes()); // magic
    expected.extend_from_slice(&1u16.to_le_bytes()); // major_version
    expected.extend_from_slice(&0u16.to_le_bytes()); // minor_version
    expected.extend_from_slice(&32u16.to_le_bytes()); // file_hdr_sz
    expected.extend_from_slice(&16u16.to_le_bytes()); // chunk_hdr_sz
    expected.extend_from_slice(&4096u32.to_le_bytes()); // blk_sz
    expected.extend_from_slice(&3u32.to_le_bytes()); // total_blks
    expected.extend_from_slice(&4u32.to_le_bytes()); // total_chunks（含 CRC）
    expected.extend_from_slice(&0u32.to_le_bytes()); // image_checksum
    expected.extend_from_slice(&0u32.to_le_bytes()); // file header padding
    assert_eq!(expected.len(), 32);
    // FILL 0x00000000 × 1 块（16 字节头 + fill 值 + 4 字节尾填充）
    expected.extend_from_slice(&0xCAC2u16.to_le_bytes());
    expected.extend_from_slice(&0u16.to_le_bytes());
    expected.extend_from_slice(&1u32.to_le_bytes());
    expected.extend_from_slice(&24u32.to_le_bytes());
    expected.extend_from_slice(&0u32.to_le_bytes()); // header padding
    expected.extend_from_slice(&0u32.to_le_bytes());
    expected.extend_from_slice(&0u32.to_le_bytes());
    // RAW × 1 块（总长 16 + 4096）
    expected.extend_from_slice(&0xCAC1u16.to_le_bytes());
    expected.extend_from_slice(&0u16.to_le_bytes());
    expected.extend_from_slice(&1u32.to_le_bytes());
    expected.extend_from_slice(&(16u32 + 4096).to_le_bytes());
    expected.extend_from_slice(&0u32.to_le_bytes()); // header padding
    expected.extend_from_slice(&raw);
    // FILL 0xFFFFFFFF × 1 块
    expected.extend_from_slice(&0xCAC2u16.to_le_bytes());
    expected.extend_from_slice(&0u16.to_le_bytes());
    expected.extend_from_slice(&1u32.to_le_bytes());
    expected.extend_from_slice(&24u32.to_le_bytes());
    expected.extend_from_slice(&0u32.to_le_bytes()); // header padding
    expected.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    expected.extend_from_slice(&0u32.to_le_bytes()); // tail padding
    // 厂商 CRC32 尾块
    let mut crc = crc32fast::Hasher::new();
    crc.update(&fill_bytes(0, 1));
    crc.update(&raw);
    crc.update(&fill_bytes(0xFFFF_FFFF, 1));
    expected.extend_from_slice(&0xCAC4u32.to_le_bytes());
    expected.extend_from_slice(&0u32.to_le_bytes());
    expected.extend_from_slice(&20u32.to_le_bytes());
    expected.extend_from_slice(&0u32.to_le_bytes()); // header padding
    expected.extend_from_slice(&crc.finalize().to_le_bytes());

    assert_eq!(
        chunk, &expected,
        "FILL/RAW/FILL 3 块的 sparse 字节布局应与厂商格式逐字节一致"
    );
    assert_eq!(chunk.len(), 32 + 24 + (16 + 4096) + 24 + 20);
    assert_eq!(chunk.len() >> 10, 4);
    assert_eq!(build_sparse_file(&image).unwrap(), *chunk);

    let reports = verify_chunks(&image, &chunks, TRACE_MAX_DOWNLOAD);
    assert_eq!(reports[0].total_blks, 3);
    assert_eq!(reports[0].total_chunks, 4);
    assert_eq!(
        reports[0].layout,
        vec![
            LayoutEntry::Fill {
                start: 0,
                blocks: 1,
                value: 0
            },
            LayoutEntry::Raw {
                start: 1,
                blocks: 1
            },
            LayoutEntry::Fill {
                start: 2,
                blocks: 1,
                value: 0xFFFF_FFFF
            },
        ]
    );
}

#[test]
fn merges_adjacent_fills_and_raws() {
    // [FILL 0x11111111 ×2][FILL 0x22222222 ×1][RAW ×1][FILL 0x11111111 ×1]
    // 前两个 FILL 值不同不合并；最后一个 FILL 与前面不相邻不合并；RAW 单独。
    let raw = raw_block(3);
    let mut image = Vec::new();
    image.extend_from_slice(&fill_bytes(0x1111_1111, 2));
    image.extend_from_slice(&fill_bytes(0x2222_2222, 1));
    image.extend_from_slice(&raw);
    image.extend_from_slice(&fill_bytes(0x1111_1111, 1));

    let chunks = build_sparse_chunks(&image, TRACE_MAX_DOWNLOAD).unwrap();
    assert_eq!(chunks.len(), 1);
    let chunk = &chunks[0];
    assert_eq!(chunk.len(), 32 + 24 + 24 + (16 + 4096) + 24 + 20);

    let reports = verify_chunks(&image, &chunks, TRACE_MAX_DOWNLOAD);
    assert_eq!(reports[0].total_chunks, 5);
    assert_eq!(
        reports[0].layout,
        vec![
            LayoutEntry::Fill {
                start: 0,
                blocks: 2,
                value: 0x1111_1111
            },
            LayoutEntry::Fill {
                start: 2,
                blocks: 1,
                value: 0x2222_2222
            },
            LayoutEntry::Raw {
                start: 3,
                blocks: 1
            },
            LayoutEntry::Fill {
                start: 4,
                blocks: 1,
                value: 0x1111_1111
            },
        ]
    );

    // 相邻 RAW 合并为一个 RAW chunk。
    let mut image = Vec::new();
    for seed in 0..3 {
        image.extend_from_slice(&raw_block(seed));
    }
    let chunks = build_sparse_chunks(&image, TRACE_MAX_DOWNLOAD).unwrap();
    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0].len(), 32 + 16 + 3 * 4096 + 20);
    let reports = verify_chunks(&image, &chunks, TRACE_MAX_DOWNLOAD);
    assert_eq!(reports[0].total_chunks, 2);
    assert_eq!(
        reports[0].layout,
        vec![LayoutEntry::Raw {
            start: 0,
            blocks: 3
        }]
    );
}

// ---------------------------------------------------------------------------
// 非 4096 倍数长度与小块边界
// ---------------------------------------------------------------------------

#[test]
fn partial_final_block_is_always_raw_and_zero_padded() {
    // 100 字节全 0x5A：残块即使字节全同也必须是 RAW，并补零到 4096。
    let image = vec![0x5Au8; 100];
    let chunks = build_sparse_chunks(&image, TRACE_MAX_DOWNLOAD).unwrap();
    assert_eq!(chunks.len(), 1);
    let chunk = &chunks[0];
    assert_eq!(chunk.len(), 32 + 16 + 4096 + 20);
    assert_eq!(chunk.len() >> 10, 4);

    let parsed = parse_sparse(chunk);
    assert_eq!(parsed.header.total_blks, 1);
    assert_eq!(parsed.header.total_chunks, 2);
    assert_eq!(parsed.chunks.len(), 1);
    assert_eq!(parsed.chunks[0].start_block, 0);
    assert_eq!(parsed.chunks[0].blocks, 1);
    match &parsed.chunks[0].kind {
        ChunkKind::Raw { payload } => {
            assert_eq!(payload.len(), 4096);
            assert!(payload[..100].iter().all(|&b| b == 0x5A));
            assert!(payload[100..].iter().all(|&b| b == 0));
        }
        other => panic!("残块应编码为 RAW，实际 {other:?}"),
    }
    verify_chunks(&image, &chunks, TRACE_MAX_DOWNLOAD);

    // 4095 字节全 0x5A：不足一整块 → RAW，补 1 个零字节。
    let image = vec![0x5Au8; BLOCK_SIZE - 1];
    let chunks = build_sparse_chunks(&image, TRACE_MAX_DOWNLOAD).unwrap();
    assert_eq!(chunks[0].len(), 32 + 16 + 4096 + 20);
    let parsed = parse_sparse(&chunks[0]);
    match &parsed.chunks[0].kind {
        ChunkKind::Raw { payload } => {
            assert_eq!(payload.len(), 4096);
            assert!(payload[..BLOCK_SIZE - 1].iter().all(|&b| b == 0x5A));
            assert_eq!(payload[BLOCK_SIZE - 1], 0);
        }
        other => panic!("4095 字节应编码为 RAW，实际 {other:?}"),
    }
    verify_chunks(&image, &chunks, TRACE_MAX_DOWNLOAD);

    // 4096 字节全 0x5A：恰好一整块 → FILL(0x5A5A5A5A)。
    let image = vec![0x5Au8; BLOCK_SIZE];
    let chunks = build_sparse_chunks(&image, TRACE_MAX_DOWNLOAD).unwrap();
    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0].len(), 32 + 24 + 20);
    let reports = verify_chunks(&image, &chunks, TRACE_MAX_DOWNLOAD);
    assert_eq!(
        reports[0].layout,
        vec![LayoutEntry::Fill {
            start: 0,
            blocks: 1,
            value: 0x5A5A_5A5A
        }]
    );
}

#[test]
fn image_lengths_around_block_boundaries() {
    // 4097 字节：整块 FILL + 1 字节残块 RAW。
    let mut image = vec![0x5Au8; BLOCK_SIZE];
    image.push(0x77);
    let chunks = build_sparse_chunks(&image, TRACE_MAX_DOWNLOAD).unwrap();
    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0].len(), 32 + 24 + 16 + 4096 + 20);
    let reports = verify_chunks(&image, &chunks, TRACE_MAX_DOWNLOAD);
    assert_eq!(reports[0].total_blks, 2);
    assert_eq!(
        reports[0].layout,
        vec![
            LayoutEntry::Fill {
                start: 0,
                blocks: 1,
                value: 0x5A5A_5A5A
            },
            LayoutEntry::Raw {
                start: 1,
                blocks: 1
            },
        ]
    );
    let parsed = parse_sparse(&chunks[0]);
    match &parsed.chunks[1].kind {
        ChunkKind::Raw { payload } => {
            assert_eq!(payload.len(), 4096);
            assert_eq!(payload[0], 0x77);
            assert!(payload[1..].iter().all(|&b| b == 0));
        }
        other => panic!("残块应为 RAW，实际 {other:?}"),
    }

    // 8192 + 100：FILL + RAW(整块) + RAW(残块) → 相邻 RAW 合并为 2 块。
    let mut image = vec![0x5Au8; BLOCK_SIZE];
    image.extend_from_slice(&raw_block(1));
    image.extend_from_slice(&raw_block(2)[..100]);
    let chunks = build_sparse_chunks(&image, TRACE_MAX_DOWNLOAD).unwrap();
    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0].len(), 32 + 24 + 16 + 2 * 4096 + 20);
    let reports = verify_chunks(&image, &chunks, TRACE_MAX_DOWNLOAD);
    assert_eq!(reports[0].total_blks, 3);
    assert_eq!(
        reports[0].layout,
        vec![
            LayoutEntry::Fill {
                start: 0,
                blocks: 1,
                value: 0x5A5A_5A5A
            },
            LayoutEntry::Raw {
                start: 1,
                blocks: 2
            },
        ]
    );

    // 1 字节：单个 RAW 块，补零。
    let image = [0xABu8];
    let chunks = build_sparse_chunks(&image, TRACE_MAX_DOWNLOAD).unwrap();
    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0].len(), 32 + 16 + 4096 + 20);
    let reports = verify_chunks(&image, &chunks, TRACE_MAX_DOWNLOAD);
    assert_eq!(
        reports[0].layout,
        vec![LayoutEntry::Raw {
            start: 0,
            blocks: 1
        }]
    );
}

#[test]
fn empty_image_yields_single_header_only_chunk() {
    // AOSP: sparse_file_new(4096, 0) + resparse 仍产出 1 个 sparse 文件：
    // total_blks = 0；厂商仍写 32 字节文件头和 1 个 CRC32 尾块。
    let chunks = build_sparse_chunks(&[], TRACE_MAX_DOWNLOAD).unwrap();
    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0].len(), 52);
    let parsed = parse_sparse(&chunks[0]);
    assert_eq!(
        parsed.header,
        SparseHeader {
            magic: SPARSE_MAGIC,
            major_version: 1,
            minor_version: 0,
            file_hdr_sz: 32,
            chunk_hdr_sz: 16,
            blk_sz: 4096,
            total_blks: 0,
            total_chunks: 1,
            image_checksum: 0,
        }
    );
    assert!(parsed.chunks.is_empty());
    let reports = verify_chunks(&[], &chunks, TRACE_MAX_DOWNLOAD);
    assert_eq!(reports[0].file_len, 52);
    assert_eq!(reports[0].kb, 0);
    assert_eq!(build_sparse_file(&[]).unwrap(), chunks[0]);

    // 空镜像同样执行 max-download-size 下限校验（厂商在 resparse 前就检查）。
    assert_eq!(
        build_sparse_chunks(&[], MIN_MAX_DOWNLOAD_SIZE).unwrap_err(),
        ERR_TOO_SMALL
    );
}

// ---------------------------------------------------------------------------
// 真实夹具：与参考 trace 的 KB 对齐 + 结构断言
// ---------------------------------------------------------------------------

#[test]
fn fixture_images_match_trace_and_round_trip() {
    // 夹具来自 `.probe/pkg`（test_pkg.zip）。
    // `ReliableData.bin`、`fwcerts.bin`、`updater.bin` 的 KB 与参考 trace 完全一致：
    //   Sending sparse 'rd' 1/1 (4 KB)...
    //   Sending sparse 'fwcerts' 1/1 (4 KB)...
    //   Sending sparse 'updater' 1/1 (0 KB)...
    // partition.bin 2188B → 4 KB（trace: ptable 1/1 (4 KB)）；
    // bootloader.ubi 90112B 与 apn.bin 17348B 是当前包尺寸（旧 trace 中旧包分别 104/12 KB）。
    let cases: [(&str, usize, usize, usize); 6] = [
        // (夹具名, 原始字节数, sparse chunk 字节数, KB = bytes >> 10)
        ("partition.bin", 2_188, 4_164, 4),
        ("bootloader.ubi", 90_112, 90_180, 88),
        ("ReliableData.bin", 65_536, 4_188, 4),
        ("updater.bin", 4_096, 76, 0),
        ("fwcerts.bin", 2_036, 4_164, 4),
        ("apn.bin", 17_348, 20_548, 20),
    ];
    for (name, image_len, expected_len, expected_kb) in cases {
        let image = fixture(name);
        assert_eq!(image.len(), image_len, "{name} 夹具长度");
        let chunks = build_sparse_chunks(&image, TRACE_MAX_DOWNLOAD)
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(chunks.len(), 1, "{name} 应切成 1 个 chunk");
        let len = chunks[0].len();
        assert_eq!(len, expected_len, "{name} sparse 字节数");
        assert_eq!(len >> 10, expected_kb, "{name} 的 KB 数");
        eprintln!(
            "{name}: {} bytes -> chunk {} bytes ({} KB)",
            image.len(),
            len,
            len >> 10
        );
        verify_chunks(&image, &chunks, TRACE_MAX_DOWNLOAD);
    }

    // ReliableData.bin：第 0 块 RAW + 后 15 块 FILL(0xFFFFFFFF) → 4 KB（trace 的 rd 1/1）。
    let image = fixture("ReliableData.bin");
    let chunks = build_sparse_chunks(&image, TRACE_MAX_DOWNLOAD).unwrap();
    let reports = verify_chunks(&image, &chunks, TRACE_MAX_DOWNLOAD);
    assert_eq!(reports[0].total_blks, 16);
    assert_eq!(reports[0].total_chunks, 3);
    assert_eq!(
        reports[0].layout,
        vec![
            LayoutEntry::Raw {
                start: 0,
                blocks: 1
            },
            LayoutEntry::Fill {
                start: 1,
                blocks: 15,
                value: 0xFFFF_FFFF
            },
        ]
    );

    // updater.bin 全零：AOSP 编码为 FILL(0) 而不是 DONT_CARE → 28+16 = 44 字节 → 0 KB
    // （trace: updater 1/1 (0 KB)）。
    let image = fixture("updater.bin");
    let chunks = build_sparse_chunks(&image, TRACE_MAX_DOWNLOAD).unwrap();
    let reports = verify_chunks(&image, &chunks, TRACE_MAX_DOWNLOAD);
    assert_eq!(
        reports[0].layout,
        vec![LayoutEntry::Fill {
            start: 0,
            blocks: 1,
            value: 0
        }]
    );

    // partition.bin 2188 字节残块：RAW 1 块，后 1908 字节补零。
    let image = fixture("partition.bin");
    let chunks = build_sparse_chunks(&image, TRACE_MAX_DOWNLOAD).unwrap();
    let parsed = parse_sparse(&chunks[0]);
    assert_eq!(parsed.header.total_blks, 1);
    assert_eq!(parsed.chunks.len(), 1);
    match &parsed.chunks[0].kind {
        ChunkKind::Raw { payload } => {
            assert_eq!(payload.len(), 4096);
            assert_eq!(&payload[..image.len()], &image[..]);
            assert!(payload[image.len()..].iter().all(|&b| b == 0));
        }
        other => panic!("partition.bin 应编码为 RAW，实际 {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// cp.bin / dsp.bin @ 1,835,008
// ---------------------------------------------------------------------------

#[test]
fn cp_bin_splits_into_two_chunks_within_limit() {
    let image = cp_bin();
    assert_eq!(image.len(), 3_231_744);
    let max = TRACE_MAX_DOWNLOAD;
    let chunks = build_sparse_chunks(&image, max).unwrap();
    let reports = verify_chunks(&image, &chunks, max);

    // AOSP move_chunks_up_to_len：
    //   budget = 1,835,008 - 56 = 1,834,952；
    //   首块（整张镜像 789 块）放不下 → file_len = 12，
    //   split = ALIGN_DOWN(1,834,952 - 12, 4096) = 447 块 (1,830,912 B)；
    //   剩余 789 - 447 = 342 块（1,400,832 B）完整进入第 2 块。
    // 因此 3,231,744 B 的 cp.bin 在 1,835,008 B 上限下只有 2 个 chunk：
    //   1/2: 447 RAW + 342 DONT_CARE = 1,830,964 B = 1788 KB（与 trace 的 1788 KB 一致）
    //   2/2: 447 DONT_CARE + 342 RAW = 1,400,884 B = 1368 KB
    // 说明：任务书里「cp.bin 应为 3 块」与 AOSP 算法不符——3.2 MB 只需 2 个 1.8 MB 块；
    // 参考 trace 里的旧包 cp 约 3.95 MB（964 块）才会切成 3 块，见
    // `old_package_trace_parity_three_chunks`。
    assert_eq!(
        chunks.len(),
        2,
        "cp.bin(789 块) 在 max=1,835,008 下按 AOSP 应为 2 个 chunk"
    );
    assert_eq!(
        reports.iter().map(|r| r.file_len).collect::<Vec<_>>(),
        vec![1_830_996, 1_400_916]
    );
    assert_eq!(
        reports.iter().map(|r| r.kb).collect::<Vec<_>>(),
        vec![1788, 1368],
        "首块 1788 KB 与参考 trace 的 Sending sparse 'cp' 1/3 (1788 KB) 一致"
    );
    eprintln!(
        "cp.bin @ {max}: chunks = {:?} (KB = {:?})",
        reports.iter().map(|r| r.file_len).collect::<Vec<_>>(),
        reports.iter().map(|r| r.kb).collect::<Vec<_>>()
    );

    for report in &reports {
        assert_eq!(report.total_blks, 789);
        assert!(report.file_len <= max as usize);
        assert!(
            report.raw_blocks + report.fill_blocks > 0,
            "每个 chunk 都必须拥有真实块"
        );
    }
    assert_eq!(reports[0].total_chunks, 3);
    assert_eq!(
        reports[0].layout,
        vec![
            LayoutEntry::Raw {
                start: 0,
                blocks: 447
            },
            LayoutEntry::DontCare {
                start: 447,
                blocks: 342
            },
        ]
    );
    assert_eq!(reports[1].total_chunks, 3);
    assert_eq!(
        reports[1].layout,
        vec![
            LayoutEntry::DontCare {
                start: 0,
                blocks: 447
            },
            LayoutEntry::Raw {
                start: 447,
                blocks: 342
            },
        ]
    );

    // 第 1 个 chunk 的 RAW 载荷与「整张镜像作为单文件」的前 447 块逐字节一致；
    // 随后是末尾 DONT_CARE(342 块) 的 12 字节头（单文件在前 447 块之后则是下一段 RAW）。
    let single = build_sparse_file(&image).unwrap();
    let raw_start = 32 + 16; // 跳过厂商文件头与 RAW chunk 头（chunk_sz 不同：789 vs 447）
    let raw_end = raw_start + 447 * BLOCK_SIZE;
    assert_eq!(
        &single[raw_start..raw_end],
        &chunks[0][raw_start..raw_end],
        "chunk1 的 RAW 载荷应与单文件前缀一致"
    );
    let mut trailing_skip_header = Vec::new();
    trailing_skip_header.extend_from_slice(&0xCAC3u16.to_le_bytes());
    trailing_skip_header.extend_from_slice(&0u16.to_le_bytes());
    trailing_skip_header.extend_from_slice(&342u32.to_le_bytes());
    trailing_skip_header.extend_from_slice(&16u32.to_le_bytes());
    trailing_skip_header.extend_from_slice(&0u32.to_le_bytes());
    assert_eq!(&chunks[0][raw_end..raw_end + 16], &trailing_skip_header[..]);
    // 第 2 个 chunk 以 447 块 DONT_CARE 开头（chunk_sz=447，total_sz=12）。
    let mut leading_skip_header = Vec::new();
    leading_skip_header.extend_from_slice(&0xCAC3u16.to_le_bytes());
    leading_skip_header.extend_from_slice(&0u16.to_le_bytes());
    leading_skip_header.extend_from_slice(&447u32.to_le_bytes());
    leading_skip_header.extend_from_slice(&16u32.to_le_bytes());
    leading_skip_header.extend_from_slice(&0u32.to_le_bytes());
    assert_eq!(&chunks[1][32..32 + 16], &leading_skip_header[..]);
}

#[test]
fn dsp_bin_single_chunk_matches_trace() {
    let image = dsp_bin();
    assert_eq!(image.len(), 995_658);
    let max = TRACE_MAX_DOWNLOAD;
    let chunks = build_sparse_chunks(&image, max).unwrap();
    let reports = verify_chunks(&image, &chunks, max);

    // 995,658 B = 243 整块 + 330 B 残块 → total_blks = 244；整张镜像一块 RAW：
    // 28 + 12 + 244*4096 = 999,464 B = 976 KB，与参考 trace
    // `Sending sparse 'dsp' 1/1 (976 KB)...` 完全一致。
    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0].len(), 999_492);
    assert_eq!(chunks[0].len() >> 10, 976);
    assert_eq!(reports[0].total_blks, 244);
    assert_eq!(reports[0].total_chunks, 2);
    assert_eq!(
        reports[0].layout,
        vec![LayoutEntry::Raw {
            start: 0,
            blocks: 244
        }]
    );
    eprintln!(
        "dsp.bin @ {max}: chunk {} bytes ({} KB)",
        chunks[0].len(),
        chunks[0].len() >> 10
    );

    let parsed = parse_sparse(&chunks[0]);
    match &parsed.chunks[0].kind {
        ChunkKind::Raw { payload } => {
            assert_eq!(payload.len(), 244 * 4096);
            assert_eq!(&payload[..image.len()], &image[..]);
            assert!(
                payload[image.len()..].iter().all(|&b| b == 0),
                "残块 330 字节之后应补零到 4096"
            );
        }
        other => panic!("dsp.bin 应编码为单个 RAW，实际 {other:?}"),
    }
    assert_eq!(chunks[0], build_sparse_file(&image).unwrap());
}

// ---------------------------------------------------------------------------
// 参考 trace 的 3 块场景（旧包 cp ≈ 3.95 MB → 964 块）
// ---------------------------------------------------------------------------

#[test]
fn old_package_trace_parity_three_chunks() {
    // 参考 trace（旧包，max-download-size = 1835008）：
    //   Sending sparse 'cp' 1/3 (1788 KB)... / 2/3 (1788 KB)... / 3/3 (280 KB)...
    // 用 964 个纯 RAW 块（3,948,544 B）复现该尺寸：
    //   chunk1: 447 RAW + 517 DC = 1,830,964 B (1788 KB)
    //   chunk2: 447 DC + 447 RAW + 70 DC = 1,830,976 B (1788 KB)
    //   chunk3: 894 DC + 70 RAW = 286,772 B (280 KB)
    let image = synth_raw_image(964 * BLOCK_SIZE);
    assert_eq!(image.len(), 3_948_544);
    let max = TRACE_MAX_DOWNLOAD;
    let chunks = build_sparse_chunks(&image, max).unwrap();
    let reports = verify_chunks(&image, &chunks, max);

    assert_eq!(reports.len(), 3, "964 块 @ 1,835,008 应切成 3 个 chunk");
    assert_eq!(
        reports.iter().map(|r| r.file_len).collect::<Vec<_>>(),
        vec![1_830_996, 1_831_012, 286_804]
    );
    assert_eq!(
        reports.iter().map(|r| r.kb).collect::<Vec<_>>(),
        vec![1788, 1788, 280],
        "KB 数应与参考 trace 的 1788/1788/280 完全一致"
    );
    eprintln!(
        "trace-parity 964 blocks @ {max}: chunks = {:?} (KB = {:?})",
        reports.iter().map(|r| r.file_len).collect::<Vec<_>>(),
        reports.iter().map(|r| r.kb).collect::<Vec<_>>()
    );
    assert_eq!(
        reports[0].layout,
        vec![
            LayoutEntry::Raw {
                start: 0,
                blocks: 447
            },
            LayoutEntry::DontCare {
                start: 447,
                blocks: 517
            },
        ]
    );
    assert_eq!(
        reports[1].layout,
        vec![
            LayoutEntry::DontCare {
                start: 0,
                blocks: 447
            },
            LayoutEntry::Raw {
                start: 447,
                blocks: 447
            },
            LayoutEntry::DontCare {
                start: 894,
                blocks: 70
            },
        ]
    );
    assert_eq!(
        reports[2].layout,
        vec![
            LayoutEntry::DontCare {
                start: 0,
                blocks: 894
            },
            LayoutEntry::Raw {
                start: 894,
                blocks: 70
            },
        ]
    );
}

// ---------------------------------------------------------------------------
// 1/8 规则
// ---------------------------------------------------------------------------

#[test]
fn one_eighth_rule_splits_and_stops() {
    let max = 65_536u32;
    // budget = 65,536 - 56 = 65,480；budget/8 = 8,185。

    // (1) 200 KB 纯 RAW（50 块）：每 chunk 15 块（12+61440=61452 <= 65480；
    // 16 块需要 65548 > 65480 溢出），前 3 块 60 KB、末块 20 KB。
    let image = synth_raw_image(200 * 1024);
    let chunks = build_sparse_chunks(&image, max).unwrap();
    let reports = verify_chunks(&image, &chunks, max);
    assert_eq!(reports.len(), 4);
    assert_eq!(
        reports.iter().map(|r| r.file_len).collect::<Vec<_>>(),
        vec![61_524, 61_540, 61_540, 20_564]
    );
    assert_eq!(
        reports.iter().map(|r| r.kb).collect::<Vec<_>>(),
        vec![60, 60, 60, 20]
    );
    eprintln!(
        "200KB raw @ {max}: chunks = {:?} (KB = {:?})",
        reports.iter().map(|r| r.file_len).collect::<Vec<_>>(),
        reports.iter().map(|r| r.kb).collect::<Vec<_>>()
    );
    assert_eq!(
        reports[0].layout,
        vec![
            LayoutEntry::Raw {
                start: 0,
                blocks: 15
            },
            LayoutEntry::DontCare {
                start: 15,
                blocks: 35
            },
        ]
    );
    assert_eq!(
        reports[1].layout,
        vec![
            LayoutEntry::DontCare {
                start: 0,
                blocks: 15
            },
            LayoutEntry::Raw {
                start: 15,
                blocks: 15
            },
            LayoutEntry::DontCare {
                start: 30,
                blocks: 20
            },
        ]
    );
    assert_eq!(
        reports[2].layout,
        vec![
            LayoutEntry::DontCare {
                start: 0,
                blocks: 30
            },
            LayoutEntry::Raw {
                start: 30,
                blocks: 15
            },
            LayoutEntry::DontCare {
                start: 45,
                blocks: 5
            },
        ]
    );
    assert_eq!(
        reports[3].layout,
        vec![
            LayoutEntry::DontCare {
                start: 0,
                blocks: 45
            },
            LayoutEntry::Raw {
                start: 45,
                blocks: 5
            },
        ]
    );

    // (2) 1/8 规则触发「不拆分」：15 RAW + 300 FILL + 10 RAW。
    // 接受 RAW(15) + FILL(300) 后 file_len = 61452 + 16 = 61468；
    // 下一块 RAW(10) 需 12+40960 = 40972 → 溢出；file_len = 61480，
    // 剩余 65480-61480 = 4000 <= 8185 → 不拆分，停在 RAW(10) 之前。
    // chunk1 仍占 61,508 / 65,536 ≈ 93.9% >= 7/8。
    let mut image = Vec::new();
    for seed in 0..15 {
        image.extend_from_slice(&raw_block(seed));
    }
    image.extend_from_slice(&fill_bytes(0xAABB_CCDD, 300));
    for seed in 15..25 {
        image.extend_from_slice(&raw_block(seed));
    }
    let chunks = build_sparse_chunks(&image, max).unwrap();
    let reports = verify_chunks(&image, &chunks, max);
    assert_eq!(reports.len(), 2);
    assert_eq!(reports[0].file_len, 61_548);
    assert_eq!(
        reports[0].layout,
        vec![
            LayoutEntry::Raw {
                start: 0,
                blocks: 15
            },
            LayoutEntry::Fill {
                start: 15,
                blocks: 300,
                value: 0xAABB_CCDD
            },
            LayoutEntry::DontCare {
                start: 315,
                blocks: 10
            },
        ]
    );
    assert_eq!(reports[1].file_len, 41_044);
    assert_eq!(
        reports[1].layout,
        vec![
            LayoutEntry::DontCare {
                start: 0,
                blocks: 315
            },
            LayoutEntry::Raw {
                start: 315,
                blocks: 10
            },
        ]
    );
    assert!(
        reports[0].file_len >= max as usize * 7 / 8,
        "1/8 规则下非末尾 chunk 应至少占 7/8 上限"
    );

    // (3) 1/8 规则触发「拆分」：5 RAW + 1 FILL + 20 RAW。
    // 接受 RAW(5)+FILL(1) 后 file_len = 20492 + 16 = 20508；
    // 下一块 RAW(20) 需 12+81920 → 溢出；file_len = 20520，
    // 剩余 44960 > 8185 → 在 ALIGN_DOWN(44960, 4096) = 40960（10 块）处拆分。
    let mut image = Vec::new();
    for seed in 0..5 {
        image.extend_from_slice(&raw_block(seed));
    }
    image.extend_from_slice(&fill_bytes(0x1122_3344, 1));
    for seed in 5..25 {
        image.extend_from_slice(&raw_block(seed));
    }
    let chunks = build_sparse_chunks(&image, max).unwrap();
    let reports = verify_chunks(&image, &chunks, max);
    assert_eq!(reports.len(), 2);
    assert_eq!(reports[0].file_len, 61_564);
    assert_eq!(
        reports[0].layout,
        vec![
            LayoutEntry::Raw {
                start: 0,
                blocks: 5
            },
            LayoutEntry::Fill {
                start: 5,
                blocks: 1,
                value: 0x1122_3344
            },
            LayoutEntry::Raw {
                start: 6,
                blocks: 10
            },
            LayoutEntry::DontCare {
                start: 16,
                blocks: 10
            },
        ]
    );
    assert_eq!(reports[1].file_len, 41_044);
    assert_eq!(
        reports[1].layout,
        vec![
            LayoutEntry::DontCare {
                start: 0,
                blocks: 16
            },
            LayoutEntry::Raw {
                start: 16,
                blocks: 10
            },
        ]
    );
}

// ---------------------------------------------------------------------------
// max-download-size 边界与极小上限
// ---------------------------------------------------------------------------

#[test]
fn max_download_size_lower_bound_is_vendor_0x1067() {
    assert_eq!(MIN_MAX_DOWNLOAD_SIZE, 0x1067);
    assert_eq!(MAX_RESPARSE_LEN, 0x4000_0000);

    // 厂商：`if (0x1067 < max)` 才继续；<= 4199 一律报错（与镜像大小无关）。
    let image = raw_block(1);
    for bad in [0u32, 1, 4096, 4097, 4198, 4199] {
        let err = match build_sparse_chunks(&image, bad) {
            Ok(_) => panic!("max={bad} 应返回错误，实际构建成功"),
            Err(err) => err,
        };
        assert_eq!(
            err, ERR_TOO_SMALL,
            "max={bad} 应返回最小 sparse 文件过小错误"
        );
        assert_eq!(
            err, "target max download size is too small to hold the minimum sparse file",
            "错误文本应与厂商日志逐字一致"
        );
    }

    // 0x1068 = 4200：恰好容纳带厂商头与 CRC32 的「1 个 RAW 块」（4164 字节）。
    let image = raw_block(1);
    let chunks = build_sparse_chunks(&image, MIN_ALLOWED_MAX).unwrap();
    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0].len(), 4164);
    verify_chunks(&image, &chunks, MIN_ALLOWED_MAX);
    eprintln!(
        "min max {MIN_ALLOWED_MAX}: 1 raw block -> {} bytes ({} KB)",
        chunks[0].len(),
        chunks[0].len() >> 10
    );
}

#[test]
fn tiny_max_download_size_never_emits_empty_or_oversized_chunks() {
    let max = MIN_ALLOWED_MAX; // 4200

    // 4 个 RAW 块 @4200：每 chunk 只能放 1 块；中间 chunk 带前后 DONT_CARE 各 12 字节。
    let mut image = Vec::new();
    for seed in 0..4 {
        image.extend_from_slice(&raw_block(seed));
    }
    let chunks = build_sparse_chunks(&image, max).unwrap();
    let reports = verify_chunks(&image, &chunks, max);
    assert_eq!(
        reports.iter().map(|r| r.file_len).collect::<Vec<_>>(),
        vec![4_180, 4_196, 4_196, 4_180]
    );
    assert_eq!(
        reports[0].layout,
        vec![
            LayoutEntry::Raw {
                start: 0,
                blocks: 1
            },
            LayoutEntry::DontCare {
                start: 1,
                blocks: 3
            },
        ]
    );
    assert_eq!(
        reports[1].layout,
        vec![
            LayoutEntry::DontCare {
                start: 0,
                blocks: 1
            },
            LayoutEntry::Raw {
                start: 1,
                blocks: 1
            },
            LayoutEntry::DontCare {
                start: 2,
                blocks: 2
            },
        ]
    );
    assert_eq!(
        reports[2].layout,
        vec![
            LayoutEntry::DontCare {
                start: 0,
                blocks: 2
            },
            LayoutEntry::Raw {
                start: 2,
                blocks: 1
            },
            LayoutEntry::DontCare {
                start: 3,
                blocks: 1
            },
        ]
    );
    assert_eq!(
        reports[3].layout,
        vec![
            LayoutEntry::DontCare {
                start: 0,
                blocks: 3
            },
            LayoutEntry::Raw {
                start: 3,
                blocks: 1
            },
        ]
    );
    assert!(
        chunks
            .iter()
            .all(|c| !c.is_empty() && c.len() <= max as usize)
    );

    // AOSP 的 0 长度拆块边界：3 个不同 FILL 块 + 1 RAW 块 @4200。
    // 接受 3 个 FILL 后 file_len = 48+12 = 60，剩余预算 4144-60 = 4084 > 4144/8；
    // AOSP 会在 ALIGN_DOWN(4084,4096)=0 处拆 RAW 块（产生 0 长度块）；
    // 本实现改为不拆分、当前 chunk 结束（仅 3 个 FILL），RAW 块进入下一个 chunk。
    let mut image = Vec::new();
    image.extend_from_slice(&fill_bytes(1, 1));
    image.extend_from_slice(&fill_bytes(2, 1));
    image.extend_from_slice(&fill_bytes(3, 1));
    image.extend_from_slice(&raw_block(9));
    let chunks = build_sparse_chunks(&image, max).unwrap();
    let reports = verify_chunks(&image, &chunks, max);
    assert_eq!(
        reports.iter().map(|r| r.file_len).collect::<Vec<_>>(),
        vec![140, 4_180]
    );
    assert_eq!(
        reports[0].layout,
        vec![
            LayoutEntry::Fill {
                start: 0,
                blocks: 1,
                value: 1
            },
            LayoutEntry::Fill {
                start: 1,
                blocks: 1,
                value: 2
            },
            LayoutEntry::Fill {
                start: 2,
                blocks: 1,
                value: 3
            },
            LayoutEntry::DontCare {
                start: 3,
                blocks: 1
            },
        ]
    );
    assert_eq!(
        reports[1].layout,
        vec![
            LayoutEntry::DontCare {
                start: 0,
                blocks: 3
            },
            LayoutEntry::Raw {
                start: 3,
                blocks: 1
            },
        ]
    );
    assert!(
        reports.iter().all(|r| r.raw_blocks + r.fill_blocks > 0),
        "极小上限下也不得产生空 chunk"
    );
}

#[test]
fn max_download_size_above_one_gib_is_clamped() {
    let image = synth_raw_image(200 * 1024);
    let single = build_sparse_file(&image).unwrap();
    for max in [MAX_RESPARSE_LEN, MAX_RESPARSE_LEN + 1, u32::MAX] {
        let chunks = build_sparse_chunks(&image, max).unwrap();
        assert_eq!(chunks.len(), 1, "max={max} 时小镜像不应被切块");
        assert_eq!(chunks[0], single);
        verify_chunks(&image, &chunks, max);
    }
}

// ---------------------------------------------------------------------------
// 混合镜像：多上限下全面校验
// ---------------------------------------------------------------------------

#[test]
fn mixed_image_all_invariants_across_limits() {
    // [FILL 0xAAAAAAAA ×3][RAW ×4][FILL 0 ×2][RAW ×2][FILL 0xDEADBEEF ×5][RAW 残块 100B]
    let mut image = Vec::new();
    image.extend_from_slice(&fill_bytes(0xAAAA_AAAA, 3));
    for seed in 0..4 {
        image.extend_from_slice(&raw_block(seed));
    }
    image.extend_from_slice(&fill_bytes(0, 2));
    for seed in 4..6 {
        image.extend_from_slice(&raw_block(seed));
    }
    image.extend_from_slice(&fill_bytes(0xDEAD_BEEF, 5));
    image.extend_from_slice(&raw_block(9)[..100]);
    assert_eq!(image.len(), 16 * BLOCK_SIZE + 100);

    for max in [
        MIN_ALLOWED_MAX,
        8_192,
        12_000,
        65_536,
        TRACE_MAX_DOWNLOAD,
        16 * 1024 * 1024,
    ] {
        let chunks = build_sparse_chunks(&image, max).unwrap();
        let reports = verify_chunks(&image, &chunks, max);
        eprintln!(
            "mixed @ {max}: {} chunks, sizes {:?} (KB {:?})",
            chunks.len(),
            reports.iter().map(|r| r.file_len).collect::<Vec<_>>(),
            reports.iter().map(|r| r.kb).collect::<Vec<_>>()
        );
        assert!(chunks.iter().all(|c| c.len() <= max as usize));
        assert!(reports.iter().all(|r| r.raw_blocks + r.fill_blocks > 0));
    }

    // 上限足够大：单 chunk，且与单文件 API 逐字节一致。
    let single = build_sparse_file(&image).unwrap();
    let chunks = build_sparse_chunks(&image, TRACE_MAX_DOWNLOAD).unwrap();
    assert_eq!(chunks, vec![single]);
    let reports = verify_chunks(&image, &chunks, TRACE_MAX_DOWNLOAD);
    assert_eq!(reports[0].total_blks, 17);
    assert_eq!(
        reports[0].layout,
        vec![
            LayoutEntry::Fill {
                start: 0,
                blocks: 3,
                value: 0xAAAA_AAAA
            },
            LayoutEntry::Raw {
                start: 3,
                blocks: 4
            },
            LayoutEntry::Fill {
                start: 7,
                blocks: 2,
                value: 0
            },
            LayoutEntry::Raw {
                start: 9,
                blocks: 2
            },
            LayoutEntry::Fill {
                start: 11,
                blocks: 5,
                value: 0xDEAD_BEEF
            },
            LayoutEntry::Raw {
                start: 16,
                blocks: 1
            },
        ]
    );
}

// ---------------------------------------------------------------------------
// 合成数据回退（等价于无 `.probe/pkg` 的干净环境）
// ---------------------------------------------------------------------------

/// `.probe/pkg` 不存在时 cp.bin/dsp.bin 回退到同尺寸合成数据；真实 cp/dsp 均为纯
/// RAW 数据，因此合成纯 RAW 镜像应得到完全相同的切块结果。这里始终显式验证该
/// 回退路径，保证干净 checkout（无 `.probe`）下测试同样有效。
#[test]
fn synthetic_cp_dsp_sizes_match_real_images() {
    let cp = synth_raw_image(3_231_744);
    let chunks = build_sparse_chunks(&cp, TRACE_MAX_DOWNLOAD).unwrap();
    let reports = verify_chunks(&cp, &chunks, TRACE_MAX_DOWNLOAD);
    assert_eq!(reports.len(), 2);
    assert_eq!(
        reports.iter().map(|r| r.file_len).collect::<Vec<_>>(),
        vec![1_830_996, 1_400_916]
    );
    assert_eq!(
        reports.iter().map(|r| r.kb).collect::<Vec<_>>(),
        vec![1788, 1368]
    );

    let dsp = synth_raw_image(995_658);
    let chunks = build_sparse_chunks(&dsp, TRACE_MAX_DOWNLOAD).unwrap();
    let reports = verify_chunks(&dsp, &chunks, TRACE_MAX_DOWNLOAD);
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].file_len, 999_492);
    assert_eq!(reports[0].kb, 976);
    assert_eq!(reports[0].total_blks, 244);
}

// ---------------------------------------------------------------------------
// 路径 API
// ---------------------------------------------------------------------------

#[test]
fn path_api_matches_bytes_api_and_reports_errors() {
    let path = fixture_path("partition.bin");
    let bytes = fixture("partition.bin");

    let from_bytes = build_sparse_chunks(&bytes, TRACE_MAX_DOWNLOAD).unwrap();
    let from_path = build_sparse_chunks_from_path(&path, TRACE_MAX_DOWNLOAD).unwrap();
    assert_eq!(from_path, from_bytes);
    assert_eq!(from_path.len(), 1);
    assert_eq!(from_path[0].len(), 4164);

    // 上限过小时在读文件前就拒绝（与厂商先检查上限再处理镜像的顺序一致）。
    assert_eq!(
        build_sparse_chunks_from_path(&path, MIN_MAX_DOWNLOAD_SIZE).unwrap_err(),
        ERR_TOO_SMALL
    );

    // 不存在的文件：错误信息带路径上下文。
    let missing = fixture_path("__missing__.bin");
    let err = build_sparse_chunks_from_path(&missing, TRACE_MAX_DOWNLOAD).unwrap_err();
    assert!(
        err.contains("failed to read image"),
        "错误信息应说明读取失败：{err}"
    );
    assert!(err.contains("__missing__.bin"), "错误信息应包含路径：{err}");
}
