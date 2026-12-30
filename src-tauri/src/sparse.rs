//! Android sparse 镜像构建 + resparse —— 纯 Rust 实现，对齐 AOSP `libsparse` 语义。
//!
//! 替代厂商 `aboot.dll` 在 `flash` 前对镜像所做的处理：把任意原始镜像转成
//! Android sparse 格式，再按设备上报的 `max-download-size`（`getvar:max-download-size`）
//! 切成若干个 **各自独立、完整覆盖整张镜像** 的 sparse 文件（每个文件带
//! DONT_CARE 空洞），随后由 `download:<len>` + 原始字节 + `flash:<partition>`
//! 逐块下发（见 `.probe/re/libaboot_xref.txt` 的 `FUN_001571d0` / `FUN_0019d540`
//! 以及 `FUN_0018bf80`）。
//!
//! 行为与 AOSP Android 11 `system/core/libsparse` 对齐（参考
//! `.probe/ref/r11_sparse.cpp`、`r11_sparse_read.cpp`、`r11_output_file.cpp`、
//! `r11_backed_block.cpp`）：
//!
//! 1. **原始镜像 → backed blocks**（`sparse_file_read_normal` + `queue_bb`）：
//!    - 按 4096 字节分块；**完整块**内 1024 个 LE `u32` 全部相同 → FILL（值为该 word），
//!      否则 RAW；末尾不足 4096 的残块一律 RAW。
//!    - 相邻同类型块合并：相邻 RAW 合并成一个 RAW 块；相邻且 fill 值相同的 FILL 合并。
//!      注意 AOSP 对全零块也编码为 FILL(0)，**不会**编码成 DONT_CARE（即
//!      `read_normal` 里 `TODO: add flag to use skip instead of fill for buf[0] == 0`）。
//! 2. **resparse**（`sparse_file_resparse` / `move_chunks_up_to_len`）：
//!    - `max_len = min(max_download_size, 1 GiB)`；预算 `budget = max_len - 56`
//!      （56 = 28 文件头 + 12 末尾 skip 头 + 12 临时 chunk 头 + 4 CRC 占位）。
//!    - 从后向前消费 backed blocks，累计 `file_len`（含块间/前导 skip 的 12 字节头）。
//!    - 放不下时：`file_len += 12`；若本 chunk 还没有块，或 `budget - file_len > budget/8`，
//!      就在 `budget - file_len` 处（向下对齐到 4096）拆分当前块；否则停在当前块之前
//!      （AOSP 的 1/8 规则：让非末尾 chunk 尽量 ≥ 7/8 上限）。
//! 3. **序列化**（`sparse_file_write` / `sparse_count_chunks` / `write_all_blocks`，
//!    `crc=false`）：
//!    - 每个 chunk 都是独立 sparse 文件：28 字节文件头 + 前导 DONT_CARE + 本 chunk
//!      拥有的 RAW/FILL 块 + 末尾 DONT_CARE（补到 `total_blks`）。
//!    - 文件头 `total_blks = ceil(镜像长度 / 4096)`（镜像长度向上对齐到块边界），
//!      `total_chunks` = 实际写出的 chunk 头数量，`image_checksum = 0`。
//!    - RAW 的 `chunk_sz`/`total_sz` 按块对齐（末尾残块补零到 4096）；FILL 载荷为
//!      4 字节 LE fill 值；DONT_CARE 无载荷。
//!
//! # 与 AOSP / 厂商实现的差异（均为边界情形，正常镜像行为完全一致）
//!
//! - **镜像长度不是 4096 的倍数**：AOSP 的 `s->len` 保留原始未对齐长度，`write_all_blocks`
//!   在 debug 构建会触发 `assert(pad >= 0)`（release 下不写末尾 skip）；这里统一把
//!   对齐后的长度作为 `s->len`，`total_blks = ceil(len/4096)`，等价且无负 pad 问题。
//! - **AOSP 的 0 长度拆块边界**：`max_download_size` 极小（如 0x1068）且当前块前有
//!   填充块时，AOSP 可能以 `ALIGN_DOWN(remaining, 4096) == 0` 调 `backed_block_split`，
//!   产生 0 长度 backed block。这里改为不拆分、直接结束当前 chunk，保证每个 chunk
//!   至少拥有一个真实块且不出现空 chunk。
//! - **AOSP 多出的空 chunk**：当溢出但 `split` 实际是 no-op（当前块整体仍能放入预算）时，
//!   AOSP 的 `move_chunks_up_to_len` 仍返回非空指针，`sparse_file_resparse` 会多产出一个
//!   只含整段 DONT_CARE 的 chunk；这里在最后一块时不再多产出空 chunk。
//!    （`max_download_size` 与镜像尺寸正常时不会触发。）
//! - 不写 CRC32 chunk（AOSP 调用方 `crc=false`），`image_checksum` 恒为 0。
//!
//! # 调用方（引擎）用法
//!
//! ```ignore
//! let chunks = sparse::build_sparse_chunks(&image, max_download_size)?;
//! for (i, chunk) in chunks.iter().enumerate() {
//!     // 日志：Sending sparse '<part>' i+1/n (chunk.len() >> 10 KB)...
//!     // download:<chunk.len()> 后原样发送 chunk（不要再改字节）
//!     // 再 flash:<partition>
//! }
//! ```
//!
//! 每个 chunk 是完整、独立、可直接被设备 sparse writer 消费的 sparse 文件；
//! 所有 chunk 的 RAW/FILL 块在块空间上互不重叠且并集覆盖 0..total_blks，未被某个
//! chunk 拥有的块在其文件里以 DONT_CARE 表示。设备侧会跳过 DONT_CARE 块，因此分块
//! 写入等价于一次性写入整张镜像（镜像末尾按 4096 对齐补零）。

use std::collections::VecDeque;
use std::path::Path;

/// sparse 块大小（字节）。AOSP `sparse_file_import_auto` 对原始镜像固定用 4096。
pub const BLOCK_SIZE: usize = 4096;

/// sparse 文件魔数（`0xED26FF3A`，文件头小端 `u32`）。
pub const SPARSE_MAGIC: u32 = 0xED26_FF3A;

/// RAW chunk 类型：后跟 `chunk_sz * blk_sz` 字节原始数据。
pub const CHUNK_RAW: u16 = 0xCAC1;
/// FILL chunk 类型：后跟 4 字节小端填充值。
pub const CHUNK_FILL: u16 = 0xCAC2;
/// DONT_CARE chunk 类型：无载荷，设备跳过对应块（本模块不写 DONT_CARE 数据块）。
pub const CHUNK_DONT_CARE: u16 = 0xCAC3;

/// sparse 文件头固定长度（字节）。
pub const SPARSE_HEADER_SIZE: usize = 28;
/// chunk 头固定长度（字节）。
pub const CHUNK_HEADER_SIZE: usize = 12;

/// resparse 预算开销（字节）：`sizeof(sparse_header_t) + 2 * sizeof(chunk_header_t) + 4`
/// = 28 + 12 + 12 + 4 = 56（AOSP `move_chunks_up_to_len` 的 `overhead`）。
pub const RESPARSE_OVERHEAD: usize = SPARSE_HEADER_SIZE + 2 * CHUNK_HEADER_SIZE + 4;

/// resparse 单块上限：`min(max_download_size, 1 GiB)`（厂商 `FUN_001571d0` 与
/// AOSP fastboot `RESPARSE_LIMIT` 均为 `0x40000000`）。
pub const MAX_RESPARSE_LEN: u32 = 0x4000_0000;

/// 厂商允许的最小 `max-download-size` 边界：`max <= 0x1067 (4199)` 直接报错
/// （`.probe/re/libaboot_xref.txt`：`if (0x1067 < uVar11) { ...resparse... }`）。
pub const MIN_MAX_DOWNLOAD_SIZE: u32 = 0x1067;

/// `max-download-size` 过小时返回的错误文本（与厂商日志逐字一致）。
pub const ERR_TOO_SMALL: &str =
    "target max download size is too small to hold the minimum sparse file";

/// 单个被 backed 的块：原始镜像中的一段连续数据（RAW）或若干同值块（FILL）。
///
/// 与 AOSP `struct backed_block` 对应；`len` 是原始镜像字节数（只有最后一个 RAW 块
/// 可能不是 4096 的倍数），`block` 是起始块号。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BackedBlock {
    block: u64,
    len: usize,
    kind: BlockKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BlockKind {
    /// 原始数据：`offset` 为在输入镜像中的字节偏移，长度为 `BackedBlock::len`。
    Raw { offset: usize },
    /// 填充块：`value` 为重复的 LE `u32`；`len` 必为 4096 的倍数。
    Fill { value: u32 },
}

// ---------------------------------------------------------------------------
// 公开 API
// ---------------------------------------------------------------------------

/// 把原始镜像转换为若干 Android sparse 分块，每个分块的字节数 `<= max_download_size`。
///
/// - `image`：原始镜像字节（`flash` 命令对应的镜像文件内容）。
/// - `max_download_size`：设备 `getvar:max-download-size` 返回的字节数；必须
///   `> 0x1067 (4199)`，否则返回 [`ERR_TOO_SMALL`]（与厂商行为一致）。
/// - 返回 `Ok(chunks)`：至少 1 个 chunk。空镜像返回 1 个仅含 28 字节文件头的 sparse
///   文件（`total_blks = 0, total_chunks = 0`），与 AOSP `sparse_file_resparse` 一致。
///
/// 每个 `chunks[i]` 都是**完整独立**的 sparse 文件，覆盖整张对齐后的镜像：
/// 第 i 个 chunk 只写它拥有的块，其余块用 DONT_CARE 表示。调用方按顺序把
/// `chunks[i]` 原样作为 `download:<len>` 的载荷发送，再发 `flash:<partition>`。
///
/// 每个 chunk 的 `len >> 10` 即厂商日志 `Sending sparse '<part>' i/n (KB KB)...`
/// 中的数值。
pub fn build_sparse_chunks(image: &[u8], max_download_size: u32) -> Result<Vec<Vec<u8>>, String> {
    validate_max_download_size(max_download_size)?;

    // 厂商与 fastboot 都在 resparse 前把上限截到 1 GiB。
    let max_len = max_download_size.min(MAX_RESPARSE_LEN);
    let aligned_len = align_up(image.len(), BLOCK_SIZE);
    let total_blks = (aligned_len / BLOCK_SIZE) as u64;
    if total_blks > u32::MAX as u64 {
        return Err(format!(
            "image is too large for Android sparse format: {total_blks} blocks do not fit in u32"
        ));
    }

    let blocks = collect_blocks(image);
    let chunks = resparse(image, blocks, total_blks, max_len)?;

    // 防御性检查：正常算法下每个 chunk 必然 <= max_len（AOSP 的 56 字节开销 +
    // 1/8 规则保证）；这里显式兜底，避免把超限数据发给设备。
    for (index, chunk) in chunks.iter().enumerate() {
        if chunk.len() > max_len as usize {
            return Err(format!(
                "sparse chunk {}/{} is {} bytes, exceeding max download size {} bytes",
                index + 1,
                chunks.len(),
                chunk.len(),
                max_download_size
            ));
        }
    }
    Ok(chunks)
}

/// [`build_sparse_chunks`] 的文件路径版本：读取文件全部字节后调用同一实现。
///
/// 读取失败返回带路径的错误；`max_download_size` 校验先于读文件（与厂商在
/// 提取镜像前就检查上限的顺序一致）。
pub fn build_sparse_chunks_from_path(
    path: &Path,
    max_download_size: u32,
) -> Result<Vec<Vec<u8>>, String> {
    validate_max_download_size(max_download_size)?;
    let image = std::fs::read(path)
        .map_err(|err| format!("failed to read image {}: {err}", path.display()))?;
    build_sparse_chunks(&image, max_download_size)
}

/// 不切块，直接把整张原始镜像编码为单个 Android sparse 文件（`crc=false`）。
///
/// 等价于 AOSP `sparse_file_import_auto` + `sparse_file_write` 的单文件结果，
/// 也等于镜像能完整放入任一 chunk 上限时 [`build_sparse_chunks`] 返回的唯一 chunk。
/// 注意：`flash` 路径应使用 [`build_sparse_chunks`]（厂商始终按 max-download-size
/// 分块，即使镜像小于上限也会以 sparse 形式发送）。
pub fn build_sparse_file(image: &[u8]) -> Result<Vec<u8>, String> {
    let aligned_len = align_up(image.len(), BLOCK_SIZE);
    let total_blks = (aligned_len / BLOCK_SIZE) as u64;
    let blocks = collect_blocks(image);
    serialize_sparse_file(image, &blocks, total_blks)
}

// ---------------------------------------------------------------------------
// 原始镜像 → backed blocks
// ---------------------------------------------------------------------------

/// 校验 `max_download_size`：`<= 0x1067` 时报错（厂商同样拒绝）。
fn validate_max_download_size(max_download_size: u32) -> Result<(), String> {
    if max_download_size <= MIN_MAX_DOWNLOAD_SIZE {
        return Err(ERR_TOO_SMALL.to_string());
    }
    Ok(())
}

/// 完整 4096 字节块内所有 LE `u32` 相同则返回该值（FILL），否则 `None`。
///
/// 残块（长度不足 4096）一律返回 `None`，对应 AOSP `sparse_file_read_normal` 中
/// `to_read == block_size` 才判断 sparse block 的行为。
fn uniform_fill(block: &[u8]) -> Option<u32> {
    if block.len() != BLOCK_SIZE {
        return None;
    }
    let first = &block[..4];
    if block[4..].chunks_exact(4).all(|word| word == first) {
        Some(u32::from_le_bytes([first[0], first[1], first[2], first[3]]))
    } else {
        None
    }
}

/// 扫描原始镜像，生成按块号递增、互不重叠且覆盖所有块的 backed block 列表。
///
/// 合并规则与 AOSP `queue_bb` / `merge_bb` 一致：
/// - 相邻 RAW（含结尾残块）合并为一个 RAW 块；
/// - 相邻且 fill 值相同的 FILL 合并为一个 FILL 块。
fn collect_blocks(image: &[u8]) -> Vec<BackedBlock> {
    let total_blks = image.len().div_ceil(BLOCK_SIZE);
    let mut blocks: Vec<BackedBlock> = Vec::new();

    for block in 0..total_blks {
        let start = block * BLOCK_SIZE;
        let end = (start + BLOCK_SIZE).min(image.len());
        let slice = &image[start..end];
        let block_index = block as u64;

        if let Some(value) = uniform_fill(slice) {
            if let Some(last) = blocks.last_mut() {
                if let BlockKind::Fill { value: last_value } = last.kind {
                    if last_value == value {
                        // 相邻同值 FILL：合并（len 为 4096 的倍数）。
                        last.len += slice.len();
                        continue;
                    }
                }
            }
            blocks.push(BackedBlock {
                block: block_index,
                len: slice.len(),
                kind: BlockKind::Fill { value },
            });
        } else {
            if let Some(last) = blocks.last_mut() {
                if matches!(last.kind, BlockKind::Raw { .. }) {
                    // 相邻 RAW（含末尾残块）：合并为连续数据。
                    last.len += slice.len();
                    continue;
                }
            }
            blocks.push(BackedBlock {
                block: block_index,
                len: slice.len(),
                kind: BlockKind::Raw { offset: start },
            });
        }
    }
    blocks
}

/// 块占用结束位置（不含）：`block + ceil(len / BLOCK_SIZE)`。
fn block_end(bb: &BackedBlock) -> u64 {
    bb.block + bb.len.div_ceil(BLOCK_SIZE) as u64
}

/// 单个 backed block 序列化后在 sparse 文件里占用的字节数（不含其前面的 gap skip）：
/// RAW = 12 + ALIGN(len, 4096)；FILL = 12 + 4。
fn chunk_payload_size(bb: &BackedBlock) -> usize {
    match bb.kind {
        BlockKind::Fill { .. } => CHUNK_HEADER_SIZE + 4,
        BlockKind::Raw { .. } => CHUNK_HEADER_SIZE + align_up(bb.len, BLOCK_SIZE),
    }
}

/// 按 AOSP `backed_block_split` 在 `split_len`（4096 的倍数）处拆分块。
///
/// 要求 `0 < split_len < bb.len`；返回 `(prefix, remainder)`。
fn split_block(bb: BackedBlock, split_len: usize) -> (BackedBlock, BackedBlock) {
    debug_assert!(split_len > 0 && split_len < bb.len);
    debug_assert_eq!(split_len % BLOCK_SIZE, 0);
    let prefix = BackedBlock {
        block: bb.block,
        len: split_len,
        kind: bb.kind,
    };
    let rest_kind = match bb.kind {
        BlockKind::Raw { offset } => BlockKind::Raw {
            offset: offset + split_len,
        },
        BlockKind::Fill { value } => BlockKind::Fill { value },
    };
    let rest = BackedBlock {
        block: bb.block + (split_len / BLOCK_SIZE) as u64,
        len: bb.len - split_len,
        kind: rest_kind,
    };
    (prefix, rest)
}

// ---------------------------------------------------------------------------
// resparse：按 max_len 切块（移植 AOSP sparse_file_resparse / move_chunks_up_to_len）
// ---------------------------------------------------------------------------

/// 端口化的 `sparse_file_resparse`：把 backed blocks 切成若干前缀片段，每段序列化
/// 成一个独立 sparse 文件且 <= `max_len`。
///
/// 与 AOSP 一样总是返回至少一个 chunk（空镜像 → 仅文件头）。`blocks` 必须按块号
/// 递增且无重叠；`total_blks` 为对齐后的总块数。
fn resparse(
    image: &[u8],
    blocks: Vec<BackedBlock>,
    total_blks: u64,
    max_len: u32,
) -> Result<Vec<Vec<u8>>, String> {
    let max_len = max_len.min(MAX_RESPARSE_LEN);
    // 预算：扣掉 56 字节开销（28 文件头 + 12 末尾 skip 头 + 12 + 4 CRC 占位）。
    let budget = max_len as i64 - RESPARSE_OVERHEAD as i64;
    let mut remaining: VecDeque<BackedBlock> = blocks.into();
    let mut chunks: Vec<Vec<u8>> = Vec::new();

    if remaining.is_empty() {
        // AOSP sparse_file_new(4096, 0) + resparse：仍产出 1 个 sparse 文件，
        // 只有 28 字节文件头（total_blks = 0，total_chunks = 0）。
        return Ok(vec![serialize_sparse_file(image, &[], total_blks)?]);
    }

    while !remaining.is_empty() {
        let mut chunk: Vec<BackedBlock> = Vec::new();
        let mut file_len: i64 = 0;
        // 每个 chunk 重新从 0 计 last_block：非首个 chunk 的首块若 block > 0，
        // 会先写一个前导 DONT_CARE（计入 12 字节头），与 AOSP 一致。
        let mut last_block: u64 = 0;

        while let Some(&bb) = remaining.front() {
            // 与 AOSP 相同：块前若有 gap，先计入 12 字节 skip 头。
            let mut count: i64 = 0;
            if bb.block > last_block {
                count += CHUNK_HEADER_SIZE as i64;
            }
            count += chunk_payload_size(&bb) as i64;

            if file_len + count > budget {
                // AOSP：先加 12 字节（本 chunk 末尾的 DONT_CARE 头），再判断是否拆分。
                file_len += CHUNK_HEADER_SIZE as i64;
                // 1/8 规则：本 chunk 尚无块，或剩余预算 > budget/8 时拆分当前块；
                // 否则停在当前块之前（保证非末尾 chunk 至少占 ~7/8 上限）。
                let split_allowed = chunk.is_empty() || (budget - file_len > budget / 8);
                if split_allowed {
                    // AOSP 把 len - file_len 传给 backed_block_split（内部 ALIGN_DOWN）。
                    let avail = budget - file_len;
                    let split_len = if avail > 0 {
                        align_down(avail as usize, BLOCK_SIZE)
                    } else {
                        0
                    };
                    if split_len > 0 && split_len < bb.len {
                        // 拆分当前块：前缀进本 chunk，剩余部分留给下一个 chunk。
                        let (prefix, rest) = split_block(bb, split_len);
                        chunk.push(prefix);
                        remaining[0] = rest;
                    } else if split_len >= bb.len {
                        // split 是 no-op（当前块整体仍能放入）：AOSP 会把整块移入本
                        // chunk。差异：若这是最后一块，AOSP 还会多产出一个空 chunk；
                        // 这里把它纳入本 chunk 后正常结束。
                        chunk.push(remaining.pop_front().expect("front block exists"));
                    } else if chunk.is_empty() {
                        // 理论上 max_download_size >= 4200 时不会走到这里；显式报错
                        // 以保证不会空转发或死循环。
                        return Err(format!(
                            "target max download size {max_len} is too small to hold a single sparse block"
                        ));
                    }
                    // split_len == 0 且本 chunk 已有块：AOSP 此处会拆出 0 长度块
                    // （max_len 对齐到 0 时的未定义边界）；这里不拆分、直接结束本
                    // chunk，保证每个 chunk 至少含一个真实块。
                }
                break;
            }

            file_len += count;
            last_block = block_end(&bb);
            chunk.push(remaining.pop_front().expect("front block exists"));
        }

        if chunk.is_empty() {
            // 未取得任何块的兜底（正常不可达）：返回与厂商一致的错误文本。
            return Err(ERR_TOO_SMALL.to_string());
        }

        let bytes = serialize_sparse_file(image, &chunk, total_blks)?;
        debug_assert!(bytes.len() <= max_len as usize);
        chunks.push(bytes);
    }

    Ok(chunks)
}

// ---------------------------------------------------------------------------
// sparse 文件序列化（移植 sparse_count_chunks / write_all_blocks / write_sparse_*）
// ---------------------------------------------------------------------------

/// 把 `blocks`（本 chunk 拥有的 backed blocks，按块号递增）序列化为一个完整独立的
/// sparse 文件；`total_blks` 为整张对齐镜像的块数（所有 chunk 的文件头相同）。
///
/// 对应 AOSP：
/// - `sparse_count_chunks`：块前 gap → 1 个 DONT_CARE；每个块 1 个 RAW/FILL；
///   末尾未覆盖到 `total_blks` → 1 个 DONT_CARE；
/// - `output_file_init`：写 28 字节文件头（`total_chunks` 为预统计值）；
/// - `write_all_blocks`：按顺序写 skip / RAW / FILL，最后补末尾 skip。
fn serialize_sparse_file(
    image: &[u8],
    blocks: &[BackedBlock],
    total_blks: u64,
) -> Result<Vec<u8>, String> {
    let total_blks_u32 = u32::try_from(total_blks).map_err(|_| {
        format!(
            "image is too large for Android sparse format: {total_blks} blocks do not fit in u32"
        )
    })?;

    // 第一遍：统计 chunk 头数量（AOSP sparse_count_chunks）。
    let mut last_block: u64 = 0;
    let mut total_chunks: u64 = 0;
    for bb in blocks {
        debug_assert!(
            bb.block >= last_block,
            "backed blocks must be sorted and non-overlapping"
        );
        if bb.block > last_block {
            total_chunks += 1;
        }
        total_chunks += 1;
        last_block = block_end(bb);
    }
    if last_block < total_blks {
        total_chunks += 1;
    }
    let total_chunks_u32 = u32::try_from(total_chunks)
        .map_err(|_| format!("too many sparse chunks for u32: {total_chunks}"))?;

    let mut out = Vec::new();
    write_sparse_header(&mut out, total_blks_u32, total_chunks_u32);

    // 第二遍：写 chunk 数据（AOSP write_all_blocks，crc=false）。
    last_block = 0;
    for bb in blocks {
        if bb.block > last_block {
            write_skip_chunk(&mut out, bb.block - last_block)?;
        }
        match bb.kind {
            BlockKind::Fill { value } => write_fill_chunk(&mut out, bb.len, value)?,
            BlockKind::Raw { offset } => {
                let payload = image.get(offset..offset + bb.len).ok_or_else(|| {
                    format!(
                        "invalid backed block: raw range {offset}..{} is out of image bounds ({})",
                        offset + bb.len,
                        image.len()
                    )
                })?;
                write_raw_chunk(&mut out, payload)?;
            }
        }
        last_block = block_end(bb);
    }
    if last_block < total_blks {
        write_skip_chunk(&mut out, total_blks - last_block)?;
    }

    Ok(out)
}

/// 写 28 字节 sparse 文件头（小端）：
/// magic, major=1, minor=0, file_hdr_sz=28, chunk_hdr_sz=12, blk_sz=4096,
/// total_blks, total_chunks, image_checksum=0。
fn write_sparse_header(out: &mut Vec<u8>, total_blks: u32, total_chunks: u32) {
    debug_assert_eq!(SPARSE_HEADER_SIZE, 28);
    out.extend_from_slice(&SPARSE_MAGIC.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // major_version
    out.extend_from_slice(&0u16.to_le_bytes()); // minor_version
    out.extend_from_slice(&(SPARSE_HEADER_SIZE as u16).to_le_bytes());
    out.extend_from_slice(&(CHUNK_HEADER_SIZE as u16).to_le_bytes());
    out.extend_from_slice(&(BLOCK_SIZE as u32).to_le_bytes());
    out.extend_from_slice(&total_blks.to_le_bytes());
    out.extend_from_slice(&total_chunks.to_le_bytes());
    // image_checksum：AOSP 调用方 crc=false，且即使 use_crc 时该字段也保持 0。
    out.extend_from_slice(&0u32.to_le_bytes());
}

/// 写 12 字节 chunk 头：type, reserved1=0, chunk_sz（块数）, total_sz（含头字节数）。
fn write_chunk_header(out: &mut Vec<u8>, chunk_type: u16, chunk_sz: u32, total_sz: u32) {
    debug_assert_eq!(CHUNK_HEADER_SIZE, 12);
    out.extend_from_slice(&chunk_type.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // reserved1
    out.extend_from_slice(&chunk_sz.to_le_bytes());
    out.extend_from_slice(&total_sz.to_le_bytes());
}

/// 写 DONT_CARE chunk（`write_sparse_skip_chunk`）：仅 12 字节头，无载荷。
/// `blocks` 必须 > 0（AOSP 只在 gap/pad 非零时调用）。
fn write_skip_chunk(out: &mut Vec<u8>, blocks: u64) -> Result<(), String> {
    debug_assert!(blocks > 0);
    let blocks_u32 = u32::try_from(blocks)
        .map_err(|_| format!("don't-care chunk too large: {blocks} blocks do not fit in u32"))?;
    let total_sz = u32::try_from(CHUNK_HEADER_SIZE)
        .map_err(|_| "chunk header size does not fit in u32".to_string())?;
    write_chunk_header(out, CHUNK_DONT_CARE, blocks_u32, total_sz);
    Ok(())
}

/// 写 FILL chunk（`write_sparse_fill_chunk`）：12 字节头 + 4 字节 LE fill 值。
/// 长度按块向上取整（FILL 块长度本就是 4096 的倍数，取整与 AOSP 行为一致）。
fn write_fill_chunk(out: &mut Vec<u8>, len: usize, value: u32) -> Result<(), String> {
    let rnd_up_len = align_up(len, BLOCK_SIZE);
    let blocks = (rnd_up_len / BLOCK_SIZE) as u64;
    let blocks_u32 = u32::try_from(blocks)
        .map_err(|_| format!("fill chunk too large: {blocks} blocks do not fit in u32"))?;
    let total_sz = u32::try_from(CHUNK_HEADER_SIZE + 4)
        .map_err(|_| "fill chunk size does not fit in u32".to_string())?;
    write_chunk_header(out, CHUNK_FILL, blocks_u32, total_sz);
    out.extend_from_slice(&value.to_le_bytes());
    Ok(())
}

/// 写 RAW chunk（`write_sparse_data_chunk`）：12 字节头 + 原始数据 + 末尾补零到块边界。
/// `payload.len()` 可小于块大小（镜像末尾残块），AOSP 用 `zero_buf` 补零到 4096。
fn write_raw_chunk(out: &mut Vec<u8>, payload: &[u8]) -> Result<(), String> {
    let rnd_up_len = align_up(payload.len(), BLOCK_SIZE);
    let zero_len = rnd_up_len - payload.len();
    let blocks = (rnd_up_len / BLOCK_SIZE) as u64;
    let blocks_u32 = u32::try_from(blocks)
        .map_err(|_| format!("raw chunk too large: {blocks} blocks do not fit in u32"))?;
    let total_sz = u32::try_from(CHUNK_HEADER_SIZE + rnd_up_len).map_err(|_| {
        format!(
            "raw chunk too large: {} payload bytes do not fit in a u32 total_sz",
            rnd_up_len
        )
    })?;
    write_chunk_header(out, CHUNK_RAW, blocks_u32, total_sz);
    out.extend_from_slice(payload);
    if zero_len > 0 {
        out.resize(out.len() + zero_len, 0u8);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// 对齐工具
// ---------------------------------------------------------------------------

/// 向上对齐到 `align`（2 的幂）的倍数。
fn align_up(len: usize, align: usize) -> usize {
    debug_assert!(align.is_power_of_two());
    len.div_ceil(align) * align
}

/// 向下对齐到 `align`（2 的幂）的倍数。
fn align_down(len: usize, align: usize) -> usize {
    debug_assert!(align.is_power_of_two());
    len / align * align
}
