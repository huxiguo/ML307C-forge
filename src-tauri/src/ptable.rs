//! 分区表（`partition.bin` / BTPA）解析。
//!
//! 二进制布局（全部为小端序，固定 2188 字节）：
//!
//! | 偏移 | 长度 | 字段 |
//! |---|---|---|
//! | `0` | 4 | `magic: u32` = `0x41505442`（字节 `42 54 50 41`，即 ASCII `"BTPA"`） |
//! | `4` | 4 | `count: u32`，有效条目数（`1..=32`） |
//! | `8` | `32 * 68` | 32 个条目，定长 68 字节（见下） |
//! | `2184` | 4 | `crc: u32` = 前 `8 + 32 * 68` 字节的 CRC32（IEEE，与 `crc32fast` 一致） |
//!
//! 单个条目（68 字节）：
//!
//! | 条目内偏移 | 长度 | 字段 |
//! |---|---|---|
//! | `0` | 32 | `name`：NUL 填充的 ASCII/UTF-8 字符串 |
//! | `32` | 16 | `type`：NUL 填充的字符串（`raw` / `ubi` / `part` / `flash` / `group` / `cust`） |
//! | `48` | 4 | `start`：Flash 内起始地址 |
//! | `52` | 4 | `size`：分区容量 |
//! | `56` | 4 | `vstart`：运行时加载地址 |
//! | `60` | 4 | `vsize`：镜像实际大小 |
//! | `64` | 4 | `depth`：层级深度 |
//!
//! # 与真实引擎（aboot.dll 2021.04.06）的对照
//!
//! 通过 `.probe/probe` 对真实 DLL 做黑盒实验得到：
//! - 引擎只校验 `magic`、`count <= 32` 和最小长度 `8 + count * 68 + 4`；
//! - 引擎**完全不校验 CRC**：翻转存储的 CRC、甚至改动条目数据而保留旧 CRC，
//!   引擎仍正常解析并输出被修改后的值；
//! - `count = 0` 时引擎不报错，但 DOWNLOAD_INIT 的 `partitions` 为 `null`；
//!   由于前端契约要求 `partitions` 是数组，本模块按「无效」拒绝 `count = 0`；
//! - `count < 32` 时允许文件短于 2188 字节（例如 count=27 时 1848 字节即可）；
//! - 允许在 CRC 之后追加多余字节（引擎忽略）。
//!
//! 本模块的默认策略（[`parse`]）：完整校验魔数/条目数/长度；当数据达到完整
//! 2188 字节时校验 CRC32（CRC 不匹配即报错），短表（< 2188 字节，无 CRC 可校验）
//! 按引擎兼容规则放行。另提供 [`parse_strict`]（必须为完整 2188 字节且 CRC 必须
//! 匹配）与 [`parse_lenient`]（完全忽略 CRC，与真实引擎一致），供调用方按需选择。

use serde::{Deserialize, Serialize};

/// 分区表魔数：`0x41505442`（小端字节 `42 54 50 41`，即 `"BTPA"`）。
pub const PTABLE_MAGIC: u32 = 0x4150_5442;
/// 分区表最多容纳的条目数。
pub const MAX_PARTS: usize = 32;
/// `magic` + `count` 头部长度。
pub const HEADER_LEN: usize = 8;
/// 单个条目长度：`name[32] + type[16] + 5 * u32`。
pub const ENTRY_LEN: usize = 68;
/// `crc` 字段偏移（= 8 + 32 * 68）。
pub const CRC_OFFSET: usize = HEADER_LEN + MAX_PARTS * ENTRY_LEN;
/// 完整分区表长度（含末尾 CRC32）。
pub const PTABLE_SIZE: usize = CRC_OFFSET + 4;

const NAME_LEN: usize = 32;
const TYPE_LEN: usize = 16;

/// 分区表条目。
///
/// 字段声明顺序与真实引擎（jsoncpp）输出的键顺序一致（字母序），因此本结构
/// 直接序列化为 JSON 文本时与引擎 `partitions` 数组的键顺序相同；数值与
/// 前端契约 `PartitionItem` 一一对应（`depth/name/type/start/size/vstart/vsize`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Partition {
    /// 层级深度（`0` 为根节点 `all`）。
    pub depth: u32,
    /// 分区名。
    pub name: String,
    /// 分区容量（字节）。
    pub size: u32,
    /// Flash 内起始地址。
    pub start: u32,
    /// 分区类型（`raw` / `ubi` / `part` / `flash` / `group` / `cust`）。
    #[serde(rename = "type")]
    pub r#type: String,
    /// 镜像实际大小（字节）。
    pub vsize: u32,
    /// 运行时加载地址。
    pub vstart: u32,
}

/// 解析后的分区表：条目 + CRC 校验信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartitionTable {
    /// 有效条目（按文件顺序，前 `count` 个）。
    pub partitions: Vec<Partition>,
    /// 文件中存储的 CRC32；仅当数据长度达到完整 2188 字节时存在。
    pub stored_crc: Option<u32>,
    /// 按前 2184 字节重新计算的 CRC32；仅当数据长度达到完整 2188 字节时存在。
    pub computed_crc: Option<u32>,
}

impl PartitionTable {
    /// CRC 校验结果：`Some(true)` 匹配，`Some(false)` 不匹配，`None` 表示数据
    /// 过短、没有可校验的 CRC 字段。
    pub fn crc_ok(&self) -> Option<bool> {
        match (self.stored_crc, self.computed_crc) {
            (Some(stored), Some(computed)) => Some(stored == computed),
            _ => None,
        }
    }

    /// 取出条目列表。
    pub fn into_partitions(self) -> Vec<Partition> {
        self.partitions
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CrcPolicy {
    /// 数据达到完整长度时校验 CRC；短表跳过（默认）。
    VerifyIfPresent,
    /// 必须为完整长度且 CRC 必须匹配。
    Strict,
    /// 忽略 CRC（与真实引擎一致）。
    Ignore,
}

/// 解析分区表（默认策略）。
///
/// 校验魔数、条目数（`1..=32`）与长度（至少 `8 + count * 68 + 4` 字节，与引擎
/// 一致）；数据达到完整 2188 字节时校验 CRC32，不匹配则返回错误；短表（`count`
/// 较小、未包含完整 32 个条目与 CRC）按引擎兼容规则放行。
pub fn parse(data: &[u8]) -> Result<PartitionTable, String> {
    parse_with_policy(data, CrcPolicy::VerifyIfPresent)
}

/// 严格解析：要求数据至少为完整 2188 字节，且 CRC32 必须匹配。
pub fn parse_strict(data: &[u8]) -> Result<PartitionTable, String> {
    parse_with_policy(data, CrcPolicy::Strict)
}

/// 宽松解析：校验魔数/条目数/长度，但忽略 CRC32（与真实引擎行为一致）。
pub fn parse_lenient(data: &[u8]) -> Result<PartitionTable, String> {
    parse_with_policy(data, CrcPolicy::Ignore)
}

/// [`parse`] 的便捷版本：只返回条目列表。
pub fn parse_partitions(data: &[u8]) -> Result<Vec<Partition>, String> {
    parse(data).map(PartitionTable::into_partitions)
}

/// [`parse_lenient`] 的便捷版本：只返回条目列表。
pub fn parse_partitions_lenient(data: &[u8]) -> Result<Vec<Partition>, String> {
    parse_lenient(data).map(PartitionTable::into_partitions)
}

fn parse_with_policy(data: &[u8], policy: CrcPolicy) -> Result<PartitionTable, String> {
    if data.len() < HEADER_LEN {
        return Err(format!(
            "分区表数据过短：至少需要 {HEADER_LEN} 字节的头部，实际 {} 字节",
            data.len()
        ));
    }

    let magic = read_u32(data, 0);
    if magic != PTABLE_MAGIC {
        return Err(format!(
            "分区表魔数错误：期望 0x{PTABLE_MAGIC:08X}（\"BTPA\"），实际 0x{magic:08X}"
        ));
    }

    let count = read_u32(data, 4);
    if count == 0 {
        return Err("分区表条目数为 0，至少需要 1 个分区条目".to_string());
    }
    if count as usize > MAX_PARTS {
        return Err(format!(
            "分区表条目数无效：{count}（最多 {MAX_PARTS} 个条目）"
        ));
    }

    // 引擎按 count 计算最小长度：头部 + count 个条目 + 末尾 CRC 字段。
    // 完整结构（32 个条目）之外允许追加多余字节（引擎忽略）。
    let min_len = HEADER_LEN + count as usize * ENTRY_LEN + 4;
    if data.len() < min_len {
        return Err(format!(
            "分区表数据长度不足：count={count} 时至少需要 {min_len} 字节，实际 {} 字节",
            data.len()
        ));
    }

    let (stored_crc, computed_crc) = if data.len() >= PTABLE_SIZE {
        let stored = read_u32(data, CRC_OFFSET);
        let computed = crc32fast::hash(&data[..CRC_OFFSET]);
        if matches!(policy, CrcPolicy::VerifyIfPresent | CrcPolicy::Strict) && stored != computed {
            return Err(format!(
                "分区表 CRC32 校验失败：存储值 0x{stored:08X}，按前 {CRC_OFFSET} 字节计算得 0x{computed:08X}"
            ));
        }
        (Some(stored), Some(computed))
    } else {
        if matches!(policy, CrcPolicy::Strict) {
            return Err(format!(
                "分区表数据长度不足：完整分区表需要 {PTABLE_SIZE} 字节（含末尾 CRC32），实际 {} 字节",
                data.len()
            ));
        }
        (None, None)
    };

    let mut partitions = Vec::with_capacity(count as usize);
    for index in 0..count as usize {
        let offset = HEADER_LEN + index * ENTRY_LEN;
        let name = c_string(&data[offset..offset + NAME_LEN]);
        let partition_type = c_string(&data[offset + NAME_LEN..offset + NAME_LEN + TYPE_LEN]);
        let start = read_u32(data, offset + 48);
        let size = read_u32(data, offset + 52);
        let vstart = read_u32(data, offset + 56);
        let vsize = read_u32(data, offset + 60);
        let depth = read_u32(data, offset + 64);
        partitions.push(Partition {
            depth,
            name,
            size,
            start,
            r#type: partition_type,
            vsize,
            vstart,
        });
    }

    Ok(PartitionTable {
        partitions,
        stored_crc,
        computed_crc,
    })
}

fn read_u32(data: &[u8], offset: usize) -> u32 {
    let mut bytes = [0u8; 4];
    bytes.copy_from_slice(&data[offset..offset + 4]);
    u32::from_le_bytes(bytes)
}

/// 把 NUL 填充的定长字段转为字符串：截断到第一个 NUL；非法 UTF-8 以替换字符
/// 处理（分区名实际均为 ASCII）。
fn c_string(bytes: &[u8]) -> String {
    let end = bytes
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Vec<u8> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("partition.bin");
        std::fs::read(&path).expect("读取 partition.bin 夹具失败")
    }

    #[test]
    fn parses_fixture_and_verifies_crc() {
        let data = fixture();
        let table = parse(&data).expect("解析夹具分区表失败");
        assert_eq!(table.partitions.len(), 27);
        assert_eq!(table.stored_crc, Some(0xcd5d_04f3));
        assert_eq!(table.computed_crc, Some(0xcd5d_04f3));
        assert_eq!(table.crc_ok(), Some(true));

        let first = &table.partitions[0];
        assert_eq!(first.name, "all");
        assert_eq!(first.r#type, "group");
        assert_eq!(first.depth, 0);
        assert_eq!(first.start, 0);
        assert_eq!(first.size, 16_777_216);
        assert_eq!(first.vstart, 4_294_967_295);
        assert_eq!(first.vsize, 16_777_216);

        let last = table.partitions.last().expect("缺少最后一个分区");
        assert_eq!(last.name, "factory_b");
        assert_eq!(last.r#type, "raw");
        assert_eq!(last.depth, 3);
        assert_eq!(last.start, 16_711_680);
        assert_eq!(last.size, 65_536);
    }

    #[test]
    fn field_order_matches_engine_key_order() {
        // 直接序列化 Partition 时，键顺序应与引擎 jsoncpp 输出一致（字母序）。
        let text = serde_json::to_string(&Partition {
            depth: 0,
            name: "all".to_string(),
            size: 1,
            start: 2,
            r#type: "group".to_string(),
            vsize: 3,
            vstart: 4,
        })
        .expect("序列化 Partition 失败");
        assert_eq!(
            text,
            r#"{"depth":0,"name":"all","size":1,"start":2,"type":"group","vsize":3,"vstart":4}"#
        );
    }

    #[test]
    fn rejects_bad_magic() {
        let mut data = fixture();
        data[0] ^= 0xff;
        let error = parse(&data).expect_err("错误魔数必须被拒绝");
        assert!(error.contains("魔数"), "错误文案不包含魔数信息：{error}");
        let error = parse_lenient(&data).expect_err("错误魔数必须被拒绝");
        assert!(error.contains("魔数"));
    }

    #[test]
    fn rejects_invalid_count() {
        // count = 0：引擎会输出 null partitions，本模块按无效处理。
        let mut data = fixture();
        data[4..8].copy_from_slice(&0u32.to_le_bytes());
        let error = parse(&data).expect_err("count=0 必须被拒绝");
        assert!(error.contains("条目数"), "错误文案：{error}");

        // count = 33 > 32（即使 CRC 已同步更新也必须拒绝）。
        let mut data = fixture();
        data[4..8].copy_from_slice(&33u32.to_le_bytes());
        let error = parse(&data).expect_err("count=33 必须被拒绝");
        assert!(error.contains("条目数"), "错误文案：{error}");
    }

    #[test]
    fn count_limits_number_of_entries() {
        // count=5 时只输出前 5 个条目（与引擎一致）。
        let mut data = fixture();
        data[4..8].copy_from_slice(&5u32.to_le_bytes());
        let table = parse_lenient(&data).expect("count=5 应可解析");
        assert_eq!(table.partitions.len(), 5);
        assert_eq!(table.partitions[4].name, "ptable");

        // count=32 时输出全部 32 个条目（含 27 个真实条目 + 5 个空白条目）。
        let mut data = fixture();
        data[4..8].copy_from_slice(&32u32.to_le_bytes());
        let table = parse_lenient(&data).expect("count=32 应可解析");
        assert_eq!(table.partitions.len(), 32);
        assert_eq!(table.partitions[27].name, "");
        assert_eq!(table.partitions[27].r#type, "");
    }

    #[test]
    fn length_rules_follow_engine() {
        let data = fixture();
        // count=27 时引擎最小长度为 8 + 27*68 + 4 = 1848。
        let short = &data[..1848];
        let table = parse(short).expect("1848 字节的 count=27 短表应可解析");
        assert_eq!(table.partitions.len(), 27);
        assert_eq!(table.crc_ok(), None);
        assert_eq!(table.stored_crc, None);

        // 短 1 字节必须被拒绝。
        let error = parse(&data[..1847]).expect_err("1847 字节必须被拒绝");
        assert!(error.contains("长度"), "错误文案：{error}");

        // 截断到 1000 字节必须被拒绝。
        let error = parse(&data[..1000]).expect_err("1000 字节必须被拒绝");
        assert!(error.contains("长度"), "错误文案：{error}");

        // 头部不足 8 字节。
        let error = parse(&data[..4]).expect_err("4 字节必须被拒绝");
        assert!(error.contains("过短"), "错误文案：{error}");
    }

    #[test]
    fn strict_requires_full_table_and_valid_crc() {
        let data = fixture();
        let short = &data[..1848];
        let error = parse_strict(short).expect_err("严格模式下短表必须被拒绝");
        assert!(error.contains("长度"), "错误文案：{error}");

        // 完整长度 + 合法 CRC。
        assert!(parse_strict(&data).is_ok());

        // 完整长度 + 错误 CRC。
        let mut bad = data.clone();
        let last = bad.len() - 1;
        bad[last] ^= 0xff;
        let error = parse_strict(&bad).expect_err("严格模式下 CRC 错误必须被拒绝");
        assert!(error.contains("CRC"), "错误文案：{error}");
    }

    #[test]
    fn default_policy_validates_crc_when_present_but_lenient_ignores_it() {
        // 只翻转存储的 CRC：默认策略拒绝；宽松策略/引擎忽略 CRC。
        let mut bad_crc = fixture();
        let last = bad_crc.len() - 1;
        bad_crc[last] ^= 0xff;

        let error = parse(&bad_crc).expect_err("默认策略应校验 CRC");
        assert!(error.contains("CRC32"), "错误文案：{error}");
        assert!(error.contains("校验失败"), "错误文案：{error}");

        let table = parse_lenient(&bad_crc).expect("宽松策略应忽略 CRC");
        assert_eq!(table.partitions.len(), 27);
        assert_eq!(table.crc_ok(), Some(false));

        // 修改条目数据但保留旧 CRC：引擎接受并输出被修改的值（实测），
        // 默认策略因 CRC 不匹配而拒绝，宽松策略与引擎一致。
        let mut mutated = fixture();
        mutated[8 + 48..8 + 52].copy_from_slice(&123_456u32.to_le_bytes());
        assert!(parse(&mutated).is_err());
        let table = parse_lenient(&mutated).expect("宽松策略应接受旧 CRC 数据");
        assert_eq!(table.partitions[0].start, 123_456);
        assert_eq!(table.crc_ok(), Some(false));
    }

    #[test]
    fn trailing_bytes_after_crc_are_ignored() {
        // 引擎接受在 CRC 之后追加额外字节；默认策略同样接受（CRC 仍按前 2184 字节校验）。
        let mut data = fixture();
        data.extend_from_slice(b"XXXX");
        let table = parse(&data).expect("追加尾部字节的分区表应可解析");
        assert_eq!(table.partitions.len(), 27);
        assert_eq!(table.crc_ok(), Some(true));
    }

    #[test]
    fn lenient_accepts_stale_crc_with_count_changed() {
        // 引擎按 count 校验长度但不校验 CRC：count=32 且保留旧 CRC 仍可解析。
        let mut data = fixture();
        data[4..8].copy_from_slice(&32u32.to_le_bytes());
        let table = parse_lenient(&data).expect("宽松策略应可解析");
        assert_eq!(table.partitions.len(), 32);
        assert_eq!(table.crc_ok(), Some(false));
        // 默认策略会因 CRC 不匹配而拒绝。
        assert!(parse(&data).is_err());
    }
}
