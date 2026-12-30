//! 生产设备编号：号段分配、单次烧录会话使用的记录镜像及其校验。
//!
//! 号码由工具生成，固件只读取最终结果：
//! `YYBBBBSSSSSS` = 两位年份 + 四位批次 + 六位流水号，全部为十进制数字。
//!
//! 计数器只在当前软件进程内有效。每个号段绑定首次匹配到的物理烧录口位置，
//! 每次新的串口握手尝试消耗一个号码；不会再保存设备与号码的对应历史。

use std::sync::Mutex;

use serde::{Deserialize, Serialize};

pub const PARTITION_NAME: &str = "devcfg";
pub const PARTITION_SIZE: usize = 4096;
pub const RECORD_SIZE: usize = 24;
pub const MAX_SERIAL: u32 = 999_999;

const MAGIC: &[u8; 4] = b"GBID";
const VERSION: u8 = 1;
const ENCODING_ASCII: u8 = 1;
const DIGITS_OFFSET: usize = 8;
const CRC_OFFSET: usize = 20;

/// 界面/宿主传入的设备编号配置。字段名与前端 camelCase 契约一致。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceIdConfig {
    /// 六位固定前缀：两位年份 + 四位批次。
    pub prefix: String,
    /// 按初始串口号划分的闭区间号段。
    pub segments: Vec<IdSegment>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IdSegment {
    /// 操作员配置的串口号，例如 `COM3`。
    pub port: String,
    /// 包含在号段内的起始流水号。
    pub start: u32,
    /// 包含在号段内的结束流水号。
    pub end: u32,
}

impl DeviceIdConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.prefix.len() != 6 || !self.prefix.bytes().all(|b| b.is_ascii_digit()) {
            return Err("设备编号前缀必须是 6 位纯数字（2 位年份 + 4 位批次）".to_string());
        }
        if self.segments.is_empty() {
            return Err("至少需要配置一个串口编号段".to_string());
        }

        let mut normalized: Vec<(String, u32, u32)> = Vec::with_capacity(self.segments.len());
        for (index, segment) in self.segments.iter().enumerate() {
            let row = index + 1;
            let port = segment.port.trim();
            if port.is_empty() {
                return Err(format!("第 {row} 个编号段没有填写串口"));
            }
            if !port.is_ascii() {
                return Err(format!("第 {row} 个编号段的串口名必须是 ASCII 字符"));
            }
            let port = port.to_ascii_uppercase();
            if normalized.iter().any(|(existing, _, _)| existing == &port) {
                return Err(format!("串口 {port} 配置了多个编号段"));
            }
            if segment.start > MAX_SERIAL || segment.end > MAX_SERIAL {
                return Err(format!(
                    "串口 {port} 的号段必须在 000000～999999 内"
                ));
            }
            if segment.start > segment.end {
                return Err(format!("串口 {port} 的起始号码大于结束号码"));
            }
            for (previous_index, (previous_port, previous_start, previous_end)) in
                normalized.iter().enumerate()
            {
                if segment.start <= *previous_end && *previous_start <= segment.end {
                    return Err(format!(
                        "串口 {port} 与第 {} 个编号段（{previous_port}）重叠，请调整号段",
                        previous_index + 1
                    ));
                }
            }
            normalized.push((port, segment.start, segment.end));
        }
        Ok(())
    }
}

#[derive(Debug)]
struct RuntimeSegment {
    configured_port: String,
    bound_location: Option<String>,
    end: u32,
    next: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Allocation {
    pub number: String,
    pub port: String,
    /// `None` 表示该号段刚才分配的是最后一个号码。
    pub next: Option<u32>,
}

/// 进程内分配器。配置不变时跨多次“开始烧录”保留计数；配置改变或进程退出即重置。
#[derive(Debug)]
pub struct IdentityAllocator {
    config: DeviceIdConfig,
    segments: Mutex<Vec<RuntimeSegment>>,
}

impl IdentityAllocator {
    pub fn new(config: DeviceIdConfig) -> Result<Self, String> {
        config.validate()?;
        let segments = config
            .segments
            .iter()
            .map(|segment| RuntimeSegment {
                configured_port: segment.port.trim().to_ascii_uppercase(),
                bound_location: None,
                end: segment.end,
                next: segment.start,
            })
            .collect();
        Ok(Self {
            config,
            segments: Mutex::new(segments),
        })
    }

    pub fn config(&self) -> &DeviceIdConfig {
        &self.config
    }

    /// 为一次新的串口握手/重连尝试取号。
    ///
    /// 第一次见到某个物理烧录口时，用当前串口号匹配配置；匹配成功后把号段绑定到
    /// `location`，后续同口即使 COM 号变化也继续使用原号段。
    pub fn allocate(&self, path: &str, location: &str) -> Result<Allocation, String> {
        let mut segments = self
            .segments
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        let index = segments
            .iter()
            .position(|segment| segment.bound_location.as_deref() == Some(location))
            .or_else(|| {
                let path_key = path.trim().to_ascii_uppercase();
                segments.iter().position(|segment| {
                    segment.bound_location.is_none() && segment.configured_port == path_key
                })
            })
            .ok_or_else(|| {
                format!(
                    "端口 {path}（{location}）没有分配编号段；请停止后为这个串口配置号段再开始"
                )
            })?;

        let segment = &mut segments[index];
        if segment.bound_location.is_none() {
            segment.bound_location = Some(location.to_string());
        }
        if segment.next > segment.end {
            return Err(format!(
                "串口 {}（{location}）的编号段 {:06}～{:06} 已用完，已停止烧录",
                segment.configured_port, self.config.segments[index].start, segment.end
            ));
        }

        let serial = segment.next;
        segment.next = segment.next.saturating_add(1);
        let number = format!("{}{:06}", self.config.prefix, serial);
        let next = (segment.next <= segment.end).then_some(segment.next);
        Ok(Allocation {
            number,
            port: segment.configured_port.clone(),
            next,
        })
    }
}

/// 构造烧录到 `devcfg` 的完整 4 KiB 镜像。
///
/// 前 24 字节为记录，其余全部是 NOR 擦除态 `0xFF`：
/// `magic[4]="GBID" | version u8 | len u8 | encoding u8 | reserved u8 |
///  ASCII digits[12] | CRC32-IEEE（覆盖前 20 字节，小端）`。
pub fn make_record_image(number: &str) -> Result<Vec<u8>, String> {
    if number.len() != 12 || !number.bytes().all(|b| b.is_ascii_digit()) {
        return Err("要烧录的设备编号不是 12 位纯数字".to_string());
    }
    let mut image = vec![0xFF; PARTITION_SIZE];
    image[0..4].copy_from_slice(MAGIC);
    image[4] = VERSION;
    image[5] = 12;
    image[6] = ENCODING_ASCII;
    image[7] = 0;
    image[DIGITS_OFFSET..DIGITS_OFFSET + 12].copy_from_slice(number.as_bytes());
    let crc = crc32fast::hash(&image[..CRC_OFFSET]);
    image[CRC_OFFSET..CRC_OFFSET + 4].copy_from_slice(&crc.to_le_bytes());
    Ok(image)
}

pub fn record_number(image: &[u8]) -> Result<String, String> {
    if image.len() < PARTITION_SIZE {
        return Err("编号记录镜像不完整".to_string());
    }
    if &image[..4] != MAGIC {
        return Err("编号记录 magic 错误".to_string());
    }
    if image[4] != VERSION || image[5] != 12 || image[6] != ENCODING_ASCII {
        return Err("编号记录版本或布局错误".to_string());
    }
    let stored = u32::from_le_bytes(image[CRC_OFFSET..CRC_OFFSET + 4].try_into().unwrap());
    if stored != crc32fast::hash(&image[..CRC_OFFSET]) {
        return Err("编号记录 CRC32 校验失败".to_string());
    }
    let bytes = &image[DIGITS_OFFSET..DIGITS_OFFSET + 12];
    if !bytes.iter().all(u8::is_ascii_digit) {
        return Err("编号记录包含非数字字符".to_string());
    }
    Ok(String::from_utf8(bytes.to_vec()).unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> DeviceIdConfig {
        DeviceIdConfig {
            prefix: "261203".to_string(),
            segments: vec![
                IdSegment {
                    port: "COM3".to_string(),
                    start: 0,
                    end: 100_000,
                },
                IdSegment {
                    port: "COM4".to_string(),
                    start: 100_001,
                    end: 200_000,
                },
            ],
        }
    }

    #[test]
    fn validates_prefix_range_and_overlap() {
        assert!(config().validate().is_ok());
        let mut bad = config();
        bad.prefix = "26A203".to_string();
        assert!(bad.validate().unwrap_err().contains("前缀"));
        let mut bad = config();
        bad.segments[1].start = 100_000;
        assert!(bad.validate().unwrap_err().contains("重叠"));
        let mut bad = config();
        bad.segments[0].end = 1_000_000;
        assert!(bad.validate().unwrap_err().contains("999999"));
    }

    #[test]
    fn counters_are_independent_and_retries_consume_numbers() {
        let allocator = IdentityAllocator::new(config()).unwrap();
        let first = allocator.allocate("COM3", "usb-port-a").unwrap();
        assert_eq!(first.number, "261203000000");
        assert_eq!(first.next, Some(1));
        let retry = allocator.allocate("COM3", "usb-port-a").unwrap();
        assert_eq!(retry.number, "261203000001");
        let other = allocator.allocate("COM4", "usb-port-b").unwrap();
        assert_eq!(other.number, "261203100001");
    }

    #[test]
    fn segment_is_bound_to_physical_location_when_com_changes() {
        let allocator = IdentityAllocator::new(config()).unwrap();
        assert_eq!(
            allocator.allocate("COM3", "usb-port-a").unwrap().number,
            "261203000000"
        );
        assert_eq!(
            allocator.allocate("COM9", "usb-port-a").unwrap().number,
            "261203000001"
        );
    }

    #[test]
    fn exhausted_segment_fails_closed() {
        let mut cfg = config();
        cfg.segments = vec![IdSegment {
            port: "COM3".to_string(),
            start: 999_998,
            end: 999_999,
        }];
        let allocator = IdentityAllocator::new(cfg).unwrap();
        assert_eq!(
            allocator.allocate("COM3", "p").unwrap().number,
            "261203999998"
        );
        let last = allocator.allocate("COM3", "p").unwrap();
        assert_eq!(last.number, "261203999999");
        assert_eq!(last.next, None);
        assert!(allocator
            .allocate("COM3", "p")
            .unwrap_err()
            .contains("已用完"));
    }

    #[test]
    fn record_image_round_trip_and_corruption_detection() {
        let image = make_record_image("261203000010").unwrap();
        assert_eq!(image.len(), PARTITION_SIZE);
        assert_eq!(record_number(&image).unwrap(), "261203000010");
        assert_eq!(&image[24..32], &[0xFF; 8]);
        let mut corrupt = image;
        corrupt[DIGITS_OFFSET + 11] = b'1';
        assert!(record_number(&corrupt).unwrap_err().contains("CRC32"));
    }
}
