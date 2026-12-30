//! 固件包（aboot release package，`.zip`）解析 —— 原生 Rust 实现。
//!
//! 替代原 `aboot.dll` 的 `aboot_download_init` 包解析：直接读取 ZIP 中的
//! `download.json` 与 `partition.bin`，补齐每条命令的镜像大小并解析分区表，
//! 输出与真实引擎 DOWNLOAD_INIT 事件一致的数据结构（见
//! `.probe/oracle/download_init.json` 与前端 `PackagePreview` 契约）。
//!
//! # 包结构
//!
//! - ZIP 根目录 `download.json`：UTF-8 JSON 数组，命令表（`call` / `partition` /
//!   `flash` / `erase` / `require` / `progress` / `fuse` 等）。引擎按原顺序输出。
//! - ZIP 根目录 `partition.bin`：BTPA 二进制分区表（见 [`crate::ptable`]）。
//!   **固定按条目名 `partition.bin` 查找**，与命令表中的 `partition` 命令无关；
//!   即使命令表里没有引用它，只要存在就会被解析并输出 `partitions`。
//! - 其余条目为镜像文件，文件名由命令的 `image` 字段指定。
//!
//! 烧录阶段读取镜像原始字节请使用 [`read_image`]（或 [`read_image_from_command`]）：
//! 它与 `imageSize` 使用完全相同的查找键规则（见下文第 2、3 条），不会重复实现路径逻辑。
//!
//! # 命令补全规则（经真实引擎黑盒实验确认）
//!
//! 对 `download.json` 数组中的每个命令对象，原样复制所有字段（未知字段也保留），
//! 然后：
//!
//! 1. 若缺少 `image` 键，则补 `"image": null`；已有 `image` 则保留原值/类型。
//! 2. 把 `image` 转成字符串：字符串原样（空串视为无镜像）；数字/布尔按其文本形式
//!    （如 `123` → `"123"`、`true` → `"true"`）；`null`/缺失视为无镜像。
//!    **镜像查找与命令类型无关**：只要 `image` 非空，即使是 `require` 或未知命令
//!    类型也会补全（`erase` 带 `image` 时同样补全）。
//! 3. 若存在非空 `version-bootrom` 值（非 `null`），镜像查找名变为
//!    `<version-bootrom>/<image>`（例如 `"1.2.3"` + `"cp.bin"` →
//!    `"1.2.3/cp.bin"`）；为空串时会拼成 `"/<image>"`（引擎实测行为）。
//!    注意 `version-bootrom` 的值会原样保留在输出中（数字/布尔也保留其 JSON 类型），
//!    仅用于拼接查找路径。
//! 4. 在 ZIP 中按精确条目名查找（区分大小写，支持 `images/xxx` 这类带目录的路径）：
//!    - 找到：写入 `imageSize`（ZIP 条目的未压缩大小，覆盖输入里已有的值）；若输出
//!      对象没有 `version-bootrom` 键则补 `"version-bootrom": null`；
//!    - 找不到：整个解析失败。真实引擎会记录 `archive does not contain '<name>'`，
//!      然后发出只含 `event`、没有 `commands`/`partitions` 的 DOWNLOAD_INIT 事件
//!      （参考 UI 会因此出错）；本实现直接返回可读错误。
//! 5. 若 `image` 为空/缺失/`null`：不补 `imageSize`、也不补 `version-bootrom`
//!    （对象里已有的 `version-bootrom` 原样保留）。
//!
//! 因此无需按命令类型硬编码字段：从 `download.json` 出发，上述规则即可精确复现
//! oracle 中每种命令的键集合（`require`/`progress` + `image:null`；`call`/
//! `partition` + `imageSize` + `version-bootrom:null`；`flash` 另保留 `partition`、
//! `weight`；`erase` 保留 `productionOnly` 等）。
//!
//! # 与真实引擎的已知差异
//!
//! - 镜像/`version-bootrom` 为对象或数组时，真实引擎的处理线程会静默卡死（无
//!   DOWNLOAD_INIT 事件）；本实现返回明确的类型错误。
//! - `download.json` 顶层不是数组时（如 `{"commands":[...]}`），真实引擎同样卡死；
//!   本实现返回「顶层必须是 JSON 数组」错误。顶层为 JSON 字符串时引擎会按字符
//!   遍历，本实现按非法包拒绝。
//! - 文件带 UTF-8 BOM 时引擎报 JSON 语法错误；本实现宽容地剥离 BOM 后解析。
//! - 完整分区表的 CRC32：真实引擎不校验；本实现默认校验（见 [`PackageOptions`] 与
//!   [`crate::ptable`]），可通过 `verify_ptable_crc: false` 恢复引擎行为。
//! - 缺少镜像 / 缺少 `partition.bin` / 分区表无效时，本实现返回 `Err`（与原
//!   `engine::open_package` 对「DOWNLOAD_INIT 缺少 commands/partitions」的处理一致）。

use std::fs::File;
use std::io::Read;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ptable::{self, Partition};

/// ZIP 中命令表文件名。
pub const DOWNLOAD_JSON_ENTRY: &str = "download.json";
/// ZIP 中分区表文件名（引擎固定按此名查找）。
pub const PARTITION_BIN_ENTRY: &str = "partition.bin";

/// 固件包预览：与前端 `PackagePreview` / 原 `engine::PackageOpenResult` 字段一致
/// （camelCase 序列化）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackagePreview {
    /// 固件包路径（已去除首尾空白，与传入路径保持一致）。
    pub path: String,
    /// 文件名（不含目录）。
    pub name: String,
    /// 固件包文件字节数。
    pub size_bytes: u64,
    /// 从 `require` 命令 `name: "product"` 提取；缺省为空字符串。
    pub product: String,
    /// 从 `require` 命令 `name: "version"` 提取；缺省为空字符串。
    pub version: String,
    /// 从 `require` 命令 `name: "version-bootrom"` 提取；缺省为空字符串。
    pub bootrom_version: String,
    /// 补全后的命令对象（顺序与 `download.json` 一致，JSON 值与引擎
    /// DOWNLOAD_INIT 的 `commands` 数组逐项相等）。
    pub commands: Vec<Value>,
    /// 从 `partition.bin` 解析出的分区条目（顺序与引擎 DOWNLOAD_INIT 的
    /// `partitions` 数组一致）。
    pub partitions: Vec<Partition>,
}

/// 固件包解析选项。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PackageOptions {
    /// 是否校验完整 `partition.bin` 的 CRC32（默认 `true`）。
    ///
    /// - `true`：完整表（>= 2188 字节）校验 CRC，不匹配则报错；`count < 32` 的短表
    ///   没有 CRC 字段，按引擎兼容规则放行；
    /// - `false`：完全忽略 CRC，与真实引擎一致。
    ///
    /// 若希望短表也被拒绝，可直接调用 [`crate::ptable::parse_strict`]。
    pub verify_ptable_crc: bool,
}

impl Default for PackageOptions {
    fn default() -> Self {
        Self {
            verify_ptable_crc: true,
        }
    }
}

/// 解析固件包（`.zip`），返回命令表/分区表与从 `require` 提取的产品信息。
///
/// 行为与原 `engine::open_package` 的输入校验保持一致：去除路径首尾空白、要求
/// 文件存在且扩展名为 `.zip`；`path` / `name` / `size_bytes` 的取值也一致。
///
/// 失败时返回中文可读错误（缺少 `download.json`、缺少镜像、缺少 `partition.bin`、
/// 分区表无效、JSON 非法等）。
pub fn open_package(path: &str) -> Result<PackagePreview, String> {
    open_package_with_options(path, PackageOptions::default())
}

/// 与 [`open_package`] 相同，但可配置分区表 CRC 校验策略。
pub fn open_package_with_options(
    path: &str,
    options: PackageOptions,
) -> Result<PackagePreview, String> {
    let package_path = validated_package_path(path)?;
    let file_path = Path::new(package_path);
    let metadata =
        std::fs::metadata(file_path).map_err(|err| format!("读取固件包信息失败：{err}"))?;
    let size_bytes = metadata.len();
    let name = file_path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(package_path)
        .to_string();

    let mut archive = open_archive(package_path)?;

    // 1. download.json：命令表。
    let download_bytes = match read_zip_entry(&mut archive, DOWNLOAD_JSON_ENTRY) {
        Ok(bytes) => bytes,
        Err(EntryError::NotFound) => {
            return Err("固件包不完整：缺少 download.json（命令表）".to_string());
        }
        Err(EntryError::Failed(reason)) => {
            return Err(format!("读取 download.json 失败：{reason}"));
        }
    };
    let raw_commands = parse_download_json(&download_bytes)?;

    // 2. 按原顺序补全命令（镜像大小、version-bootrom 等）。
    //    注意：引擎先处理命令表，再解析分区表；本实现保持相同顺序，使错误优先级一致。
    let commands = enrich_commands(&mut archive, raw_commands)?;

    // 3. partition.bin：固定按条目名查找并解析分区表。
    let partition_bytes = match read_zip_entry(&mut archive, PARTITION_BIN_ENTRY) {
        Ok(bytes) => bytes,
        Err(EntryError::NotFound) => {
            return Err("固件包不完整：缺少 partition.bin（分区表）".to_string());
        }
        Err(EntryError::Failed(reason)) => {
            return Err(format!("读取 partition.bin 失败：{reason}"));
        }
    };
    let table = if options.verify_ptable_crc {
        ptable::parse(&partition_bytes)
    } else {
        ptable::parse_lenient(&partition_bytes)
    }
    .map_err(|err| format!("解析 partition.bin 失败：{err}"))?;

    let (product, version, bootrom_version) = extract_require_values(&commands);

    Ok(PackagePreview {
        path: package_path.to_string(),
        name,
        size_bytes,
        product,
        version,
        bootrom_version,
        commands,
        partitions: table.partitions,
    })
}

/// 从固件包 ZIP 中读取镜像的原始字节（解压后），查找规则与 `imageSize` 完全一致。
///
/// 查找键：`version_bootrom` 为 `Some` 时用 `<version_bootrom>/<image>`，为 `None` 时
/// 用 `<image>`；按精确条目名（区分大小写，可含 `images/` 等目录前缀）在 ZIP 中查找。
///
/// 注意：与真实引擎一致，**不做根目录回退**——指定了 `version_bootrom` 后只查找
/// `<version_bootrom>/<image>`；若不存在则直接报错（引擎实测：根目录存在同名条目时
/// 仍报 `archive does not contain '<version-bootrom>/<image>'`）。
///
/// 用于烧录阶段按命令读取镜像数据；`open_package` 只读取镜像大小，不读取内容。
///
/// # 示例
///
/// ```no_run
/// # fn demo(path: &str) -> Result<(), String> {
/// // 根目录镜像：
/// let cp = gb05_forge_lib::package::read_image(path, "cp.bin", None)?;
/// // 带 version-bootrom 前缀的镜像（对应命令里的 "version-bootrom": "1.2.3"）：
/// let boot = gb05_forge_lib::package::read_image(path, "preboot.img", Some("1.2.3"))?;
/// # let _ = (cp, boot);
/// # Ok(())
/// # }
/// ```
pub fn read_image(
    path: &str,
    image: &str,
    version_bootrom: Option<&str>,
) -> Result<Vec<u8>, String> {
    let package_path = validated_package_path(path)?;
    let Some(entry_key) = build_entry_key(image, version_bootrom) else {
        return Err("镜像文件名为空，无法从固件包读取镜像".to_string());
    };
    read_image_entry(package_path, &entry_key)
}

/// 按补全后的命令对象（含 `image` / `version-bootrom` 字段）读取镜像原始字节。
///
/// 类型转换与 [`open_package`] 的补全规则一致：`image` 可为字符串/数字/布尔
/// （`null`/缺失/空串则报错）；`version-bootrom` 为对象/数组时报类型错误。
/// 适用于烧录阶段直接拿 `PackagePreview::commands` 里的命令对象读取镜像。
pub fn read_image_from_command(path: &str, command: &Value) -> Result<Vec<u8>, String> {
    let package_path = validated_package_path(path)?;
    let image_value = command.get("image").cloned().unwrap_or(Value::Null);
    let bootrom_value = command.get("version-bootrom").cloned();
    let Some(entry_key) = command_entry_key(&image_value, bootrom_value.as_ref())? else {
        return Err("命令没有可读取的镜像（image 为空或缺失）".to_string());
    };
    read_image_entry(package_path, &entry_key)
}

// ---------------------------------------------------------------------------
// ZIP 读取辅助
// ---------------------------------------------------------------------------

/// 校验固件包路径并返回去除首尾空白后的路径（与原 `engine::open_package` 校验一致）。
fn validated_package_path(path: &str) -> Result<&str, String> {
    let package_path = path.trim();
    if package_path.is_empty() {
        return Err("请选择固件包后再打开".to_string());
    }
    let file_path = Path::new(package_path);
    if !file_path.is_file() {
        return Err(format!("固件包不存在：{package_path}"));
    }
    let is_zip = file_path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.eq_ignore_ascii_case("zip"))
        .unwrap_or(false);
    if !is_zip {
        return Err("固件包格式不正确：仅支持 .zip 格式的 aboot 发布包".to_string());
    }
    Ok(package_path)
}

/// 打开已通过 [`validated_package_path`] 校验的固件包 ZIP。
fn open_archive(package_path: &str) -> Result<zip::ZipArchive<File>, String> {
    let file = File::open(package_path).map_err(|err| format!("打开固件包失败：{err}"))?;
    zip::ZipArchive::new(file).map_err(|err| format!("固件包不是有效的 ZIP 文件：{err}"))
}

enum EntryError {
    /// ZIP 中没有该条目。
    NotFound,
    /// 条目存在但读取/解码失败。
    Failed(String),
}

/// 读取指定条目的完整内容（解压后）。
fn read_zip_entry(
    archive: &mut zip::ZipArchive<File>,
    entry_name: &str,
) -> Result<Vec<u8>, EntryError> {
    let mut file = match archive.by_name(entry_name) {
        Ok(file) => file,
        Err(zip::result::ZipError::FileNotFound) => return Err(EntryError::NotFound),
        Err(err) => return Err(EntryError::Failed(err.to_string())),
    };
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|err| EntryError::Failed(err.to_string()))?;
    Ok(bytes)
}

/// 查询 ZIP 条目（不读取内容），返回未压缩大小（即引擎输出的 `imageSize`）。
fn lookup_entry_size(
    archive: &mut zip::ZipArchive<File>,
    entry_name: &str,
) -> Result<u64, EntryError> {
    match archive.by_name(entry_name) {
        Ok(file) => Ok(file.size()),
        Err(zip::result::ZipError::FileNotFound) => Err(EntryError::NotFound),
        Err(err) => Err(EntryError::Failed(err.to_string())),
    }
}

/// 打开固件包并按查找键读取镜像原始字节。
fn read_image_entry(package_path: &str, entry_key: &str) -> Result<Vec<u8>, String> {
    let mut archive = open_archive(package_path)?;
    match read_zip_entry(&mut archive, entry_key) {
        Ok(bytes) => Ok(bytes),
        Err(EntryError::NotFound) => Err(format!("固件包不完整：ZIP 中缺少镜像文件 '{entry_key}'")),
        Err(EntryError::Failed(reason)) => {
            Err(format!("读取 ZIP 条目 '{entry_key}' 失败：{reason}"))
        }
    }
}

// ---------------------------------------------------------------------------
// download.json 解析与命令补全
// ---------------------------------------------------------------------------

/// 解析 `download.json`：容忍 UTF-8 BOM，要求顶层是 JSON 数组。
fn parse_download_json(bytes: &[u8]) -> Result<Vec<Value>, String> {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let text = std::str::from_utf8(bytes)
        .map_err(|err| format!("解析 download.json 失败：内容不是有效的 UTF-8 文本（{err}）"))?;
    let value: Value =
        serde_json::from_str(text).map_err(|err| format!("解析 download.json 失败：{err}"))?;
    match value {
        Value::Array(items) => Ok(items),
        other => Err(format!(
            "解析 download.json 失败：顶层必须是 JSON 数组（命令列表），实际为 {}",
            json_type_name(&other)
        )),
    }
}

fn json_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "布尔值",
        Value::Number(_) => "数字",
        Value::String(_) => "字符串",
        Value::Array(_) => "数组",
        Value::Object(_) => "对象",
    }
}

/// 按真实引擎规则补全命令表：保留全部原字段与顺序，仅补 `image` / `imageSize` /
/// `version-bootrom`（详见模块文档）。
fn enrich_commands(
    archive: &mut zip::ZipArchive<File>,
    commands: Vec<Value>,
) -> Result<Vec<Value>, String> {
    let mut enriched = Vec::with_capacity(commands.len());
    for (index, item) in commands.into_iter().enumerate() {
        let position = index + 1;
        let mut object = match item {
            Value::Object(object) => object,
            other => {
                return Err(format!(
                    "解析 download.json 失败：第 {position} 项不是 JSON 对象（实际为 {}）",
                    json_type_name(&other)
                ));
            }
        };

        // 1. 一律确保存在 image 键（缺失补 null；已有值保持不变）。
        if !object.contains_key("image") {
            object.insert("image".to_string(), Value::Null);
        }

        let image_value = object.get("image").cloned().unwrap_or(Value::Null);
        let bootrom_value = object.get("version-bootrom").cloned();

        // 2. 仅当 image 为非空标量时，才把它当镜像文件查找并补全。
        let entry_key = command_entry_key(&image_value, bootrom_value.as_ref())
            .map_err(|reason| format!("解析 download.json 失败：第 {position} 项的 {reason}"))?;
        if let Some(entry_key) = entry_key {
            let size = match lookup_entry_size(archive, &entry_key) {
                Ok(size) => size,
                Err(EntryError::NotFound) => {
                    let command = object
                        .get("command")
                        .and_then(Value::as_str)
                        .unwrap_or("未知命令");
                    return Err(format!(
                        "固件包不完整：ZIP 中缺少镜像文件 '{entry_key}'（download.json 第 {position} 项 {command}）"
                    ));
                }
                Err(EntryError::Failed(reason)) => {
                    return Err(format!("读取 ZIP 条目 '{entry_key}' 失败：{reason}"));
                }
            };
            object.insert("imageSize".to_string(), Value::from(size));
            if !object.contains_key("version-bootrom") {
                object.insert("version-bootrom".to_string(), Value::Null);
            }
        }

        enriched.push(Value::Object(object));
    }
    Ok(enriched)
}

/// 由 `image` / `version-bootrom` 两个 JSON 值计算 ZIP 查找键。
///
/// - 返回 `Ok(None)`：`image` 为 `null`/缺失/空串，无需查找；
/// - 返回 `Ok(Some(key))`：需要在 ZIP 中查找该条目；
/// - 返回 `Err`：`image` 或 `version-bootrom` 为对象/数组（引擎会卡死，本实现报错）。
///
/// 仅当 `image` 为非空标量时才检查 `version-bootrom` 的类型（`image` 为空时
/// `version-bootrom` 原样保留、不参与查找，与引擎一致）。
fn command_entry_key(image: &Value, bootrom: Option<&Value>) -> Result<Option<String>, String> {
    let Some(image_name) = image_name_from_value(image)? else {
        return Ok(None);
    };
    let prefix = bootrom_prefix_from_value(bootrom)?;
    Ok(build_entry_key(&image_name, prefix.as_deref()))
}

/// 把 `image` 字段值转成查找用文件名：字符串原样、数字/布尔转文本、`null`/空串
/// 返回 `None`（不查找）；对象/数组报错。
fn image_name_from_value(image: &Value) -> Result<Option<String>, String> {
    match image {
        Value::String(text) => Ok(if text.is_empty() {
            None
        } else {
            Some(text.clone())
        }),
        Value::Number(number) => Ok(Some(number.to_string())),
        Value::Bool(flag) => Ok(Some(flag.to_string())),
        Value::Null => Ok(None),
        Value::Array(_) | Value::Object(_) => {
            Err("image 字段类型不受支持（应为字符串、数字、布尔值或 null）".to_string())
        }
    }
}

/// 把 `version-bootrom` 字段值转成路径前缀：缺失/`null` 返回 `None`；字符串原样、
/// 数字/布尔转文本（空串会拼出 `/<image>`，与引擎一致）；对象/数组报错。
fn bootrom_prefix_from_value(bootrom: Option<&Value>) -> Result<Option<String>, String> {
    match bootrom {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(Value::Number(number)) => Ok(Some(number.to_string())),
        Some(Value::Bool(flag)) => Ok(Some(flag.to_string())),
        Some(Value::Array(_)) | Some(Value::Object(_)) => {
            Err("version-bootrom 字段类型不受支持（应为字符串、数字、布尔值或 null）".to_string())
        }
    }
}

/// 唯一的 ZIP 查找键构造规则（`open_package` 补全与 [`read_image`] 共用）：
/// `image` 为空则返回 `None`；有 `version-bootrom` 前缀时拼成 `<prefix>/<image>`。
fn build_entry_key(image_name: &str, version_bootrom: Option<&str>) -> Option<String> {
    if image_name.is_empty() {
        return None;
    }
    Some(match version_bootrom {
        Some(prefix) => format!("{prefix}/{image_name}"),
        None => image_name.to_string(),
    })
}

/// 从 `require` 命令提取 `product` / `version` / `version-bootrom`。
///
/// 与原 `engine::extract_require_values` 行为一致：按出现顺序遍历，后者覆盖前者；
/// `value` 支持字符串/数字/布尔，其余类型忽略；缺省为空字符串。
fn extract_require_values(commands: &[Value]) -> (String, String, String) {
    let mut product = String::new();
    let mut version = String::new();
    let mut bootrom_version = String::new();

    for item in commands {
        if item.get("command").and_then(Value::as_str) != Some("require") {
            continue;
        }
        let name = item.get("name").and_then(Value::as_str).unwrap_or_default();
        let Some(value) = item.get("value") else {
            continue;
        };
        let value = match value {
            Value::String(text) => text.clone(),
            Value::Number(number) => number.to_string(),
            Value::Bool(flag) => flag.to_string(),
            _ => continue,
        };
        match name {
            "product" => product = value,
            "version" => version = value,
            "version-bootrom" => bootrom_version = value,
            _ => {}
        }
    }

    (product, version, bootrom_version)
}
