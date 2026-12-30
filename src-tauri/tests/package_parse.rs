//! 原生固件包解析（`package` + `ptable`）的集成测试。
//!
//! 覆盖：
//! - 分区表解析与 oracle 完全一致（值、顺序、CRC）；
//! - 用夹具合成的 ZIP（真实 `download.json`/`partition.bin` + 零填充镜像）与
//!   oracle（`.probe/oracle/download_init.json`，已复制到 `tests/fixtures/`）逐字段比对；
//! - `.probe/test_pkg.zip` 真实包可用时的端到端比对（不存在时自动跳过）；
//! - 缺失镜像 / 缺失 `download.json` / 缺失 `partition.bin` / 非法 JSON 等错误路径；
//! - 命令补全边界规则（缺 `image`、`image:null`、空串、`version-bootrom` 前缀、
//!   数字图片名、`productionOnly`、未知字段保留、未知命令类型、`imageSize` 覆盖等）；
//! - 分区表 CRC 策略与引擎兼容的短表/尾部多余字节处理。

use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Value, json};

use gb05_forge_lib::package::{
    PackageOptions, PackagePreview, open_package, open_package_with_options, read_image,
    read_image_from_command,
};
use gb05_forge_lib::ptable::{
    Partition, parse as parse_ptable, parse_lenient as parse_ptable_lenient, parse_partitions,
    parse_strict as parse_ptable_strict,
};

// ---------------------------------------------------------------------------
// 夹具与临时文件
// ---------------------------------------------------------------------------

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn repo_root() -> PathBuf {
    manifest_dir()
        .parent()
        .expect("src-tauri 应有上级目录")
        .to_path_buf()
}

fn fixture_path(name: &str) -> PathBuf {
    manifest_dir().join("tests").join("fixtures").join(name)
}

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(fixture_path(name)).unwrap_or_else(|err| panic!("读取夹具 {name} 失败：{err}"))
}

fn oracle() -> Value {
    serde_json::from_slice(&fixture("download_init.json"))
        .expect("解析 download_init.json 夹具失败")
}

fn expected_commands() -> Vec<Value> {
    oracle()["commands"]
        .as_array()
        .expect("oracle.commands 应为数组")
        .clone()
}

fn expected_partitions() -> Vec<Value> {
    oracle()["partitions"]
        .as_array()
        .expect("oracle.partitions 应为数组")
        .clone()
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// 测试用临时 ZIP；离开作用域时自动删除。
struct TempZip {
    path: PathBuf,
}

impl TempZip {
    fn path_str(&self) -> &str {
        self.path.to_str().expect("临时路径应为 UTF-8")
    }
}

impl Drop for TempZip {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn temp_path(extension: &str) -> TempZip {
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let mut path = std::env::temp_dir();
    path.push(format!(
        "gb05-forge-package-parse-{}-{}.{}",
        std::process::id(),
        counter,
        extension
    ));
    TempZip { path }
}

/// 按给定条目（名称, 内容）写出一个 ZIP 文件。
fn write_zip(tag: &str, entries: Vec<(String, Vec<u8>)>) -> TempZip {
    let tmp = temp_path("zip");
    let file = std::fs::File::create(&tmp.path)
        .unwrap_or_else(|err| panic!("创建临时 ZIP（{tag}）失败：{err}"));
    let mut writer = zip::ZipWriter::new(file);
    // 与真实发布包一致：deflate 压缩。
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (name, data) in entries {
        writer
            .start_file(name.as_str(), options)
            .unwrap_or_else(|err| panic!("写入 ZIP 条目 {name} 失败：{err}"));
        writer
            .write_all(&data)
            .unwrap_or_else(|err| panic!("写入 ZIP 条目 {name} 数据失败：{err}"));
    }
    writer
        .finish()
        .unwrap_or_else(|err| panic!("完成临时 ZIP（{tag}）失败：{err}"));
    tmp
}

/// 由 `download.json` 值 + 镜像条目 + 夹具 `partition.bin` 组成 ZIP。
fn package_entries(download: &Value, images: &[(&str, &[u8])]) -> Vec<(String, Vec<u8>)> {
    let mut entries = vec![
        (
            "download.json".to_string(),
            serde_json::to_vec(download).expect("序列化 download.json 失败"),
        ),
        ("partition.bin".to_string(), fixture("partition.bin")),
    ];
    for (name, data) in images {
        entries.push((name.to_string(), data.to_vec()));
    }
    entries
}

fn build_package(tag: &str, download: &Value, images: &[(&str, &[u8])]) -> TempZip {
    write_zip(tag, package_entries(download, images))
}

fn open(tmp: &TempZip) -> Result<PackagePreview, String> {
    open_package(tmp.path_str())
}

/// 用真实 `download.json` + `partition.bin` + 零填充镜像合成完整测试包。
fn synthesized_entries() -> Vec<(String, Vec<u8>)> {
    let mut entries: Vec<(String, Vec<u8>)> = vec![
        ("download.json".to_string(), fixture("download.json")),
        ("partition.bin".to_string(), fixture("partition.bin")),
    ];
    for command in expected_commands() {
        let Some(image) = command.get("image").and_then(Value::as_str) else {
            continue;
        };
        // oracle 中镜像类命令的 version-bootrom 均为 null；非 null 时按引擎规则带前缀。
        let key = match command.get("version-bootrom").and_then(Value::as_str) {
            Some(version) => format!("{version}/{image}"),
            None => image.to_string(),
        };
        if entries.iter().any(|(name, _)| name == &key) {
            continue;
        }
        let size = command
            .get("imageSize")
            .and_then(Value::as_u64)
            .unwrap_or_else(|| panic!("oracle 中镜像命令缺少 imageSize：{command}"))
            as usize;
        // 引擎只读取 ZIP 目录中的未压缩大小，不校验镜像内容；零填充即可。
        entries.push((key, vec![0u8; size]));
    }
    entries
}

// ---------------------------------------------------------------------------
// oracle 比对辅助
// ---------------------------------------------------------------------------

/// 断言预览的命令表/分区表与 oracle 逐项相等（值、顺序、键集合均须一致）。
fn assert_matches_oracle(preview: &PackagePreview, oracle_value: &Value) {
    let want_commands = oracle_value["commands"]
        .as_array()
        .expect("oracle.commands 应为数组");
    assert_eq!(
        preview.commands.len(),
        want_commands.len(),
        "命令数量与 oracle 不一致"
    );
    for (index, (got, want)) in preview.commands.iter().zip(want_commands).enumerate() {
        assert_eq!(
            got, want,
            "commands[{index}] 与 oracle 不一致\n  实际：{got}\n  期望：{want}"
        );
    }

    let got_partitions = serde_json::to_value(&preview.partitions).expect("序列化 partitions 失败");
    let got_partitions = got_partitions
        .as_array()
        .expect("序列化后的 partitions 应为数组");
    let want_partitions = oracle_value["partitions"]
        .as_array()
        .expect("oracle.partitions 应为数组");
    assert_eq!(
        got_partitions.len(),
        want_partitions.len(),
        "分区数量与 oracle 不一致"
    );
    for (index, (got, want)) in got_partitions.iter().zip(want_partitions).enumerate() {
        assert_eq!(
            got, want,
            "partitions[{index}] 与 oracle 不一致\n  实际：{got}\n  期望：{want}"
        );
    }
}

/// 断言预览的序列化 JSON 与前端契约一致（camelCase、8 个字段、命令/分区逐项相等）。
fn assert_frontend_contract(preview: &PackagePreview, oracle_value: &Value) {
    let value = serde_json::to_value(preview).expect("序列化 PackagePreview 失败");
    let object = value.as_object().expect("PackagePreview 应序列化为对象");
    let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        vec![
            "bootromVersion",
            "commands",
            "name",
            "partitions",
            "path",
            "product",
            "sizeBytes",
            "version",
        ],
        "PackagePreview 顶层字段必须与前端契约完全一致（不多不少）"
    );
    assert_eq!(value["commands"], oracle_value["commands"]);
    assert_eq!(value["partitions"], oracle_value["partitions"]);
}

// ---------------------------------------------------------------------------
// 分区表
// ---------------------------------------------------------------------------

#[test]
fn ptable_fixture_matches_oracle() {
    let data = fixture("partition.bin");
    let table = parse_ptable(&data).expect("解析夹具分区表失败");

    // 27 个条目、CRC 与已知值一致。
    assert_eq!(table.partitions.len(), 27);
    assert_eq!(table.stored_crc, Some(0xcd5d_04f3));
    assert_eq!(table.computed_crc, Some(0xcd5d_04f3));
    assert_eq!(table.crc_ok(), Some(true));

    // 逐项与 oracle 的 partitions 相等（值、顺序、键集合）。
    let got = serde_json::to_value(&table.partitions).expect("序列化分区表失败");
    assert_eq!(
        got,
        Value::Array(expected_partitions()),
        "分区表条目与 oracle 不一致"
    );

    // 显式核对 oracle 顺序与关键字段。
    let expected = expected_partitions();
    let expected_names: Vec<&str> = expected
        .iter()
        .map(|item| item["name"].as_str().expect("oracle 分区缺少 name"))
        .collect();
    let got_names: Vec<&str> = table.partitions.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(got_names, expected_names, "分区顺序与 oracle 不一致");

    let first: &Partition = &table.partitions[0];
    assert_eq!(first.name, "all");
    assert_eq!(first.r#type, "group");
    assert_eq!(first.depth, 0);
    assert_eq!(first.start, 0);
    assert_eq!(first.size, 16_777_216);
    assert_eq!(first.vstart, 4_294_967_295);
    assert_eq!(first.vsize, 16_777_216);

    let ptable_entry = table
        .partitions
        .iter()
        .find(|p| p.name == "ptable")
        .expect("缺少 ptable 分区");
    assert_eq!(ptable_entry.r#type, "raw");
    assert_eq!(ptable_entry.depth, 3);
    assert_eq!(ptable_entry.start, 147_456);
    assert_eq!(ptable_entry.size, 4_096);
    assert_eq!(ptable_entry.vstart, 2_147_631_104);
    assert_eq!(ptable_entry.vsize, 2_188);

    // 字段序列化键名必须为 `type`（不是 `r#type`）。
    let first_json = serde_json::to_value(first).expect("序列化单条分区失败");
    assert_eq!(first_json["type"], "group");
    assert!(first_json.get("r#type").is_none());
}

#[test]
fn ptable_parse_partitions_helper_is_consistent() {
    let data = fixture("partition.bin");
    let entries = parse_partitions(&data).expect("parse_partitions 失败");
    let table = parse_ptable(&data).expect("parse 失败");
    assert_eq!(entries, table.partitions);
    assert_eq!(entries.len(), 27);
}

#[test]
fn ptable_rejects_bad_magic() {
    let mut data = fixture("partition.bin");
    data[0] ^= 0xff;
    let error = parse_ptable(&data).expect_err("错误魔数必须被拒绝");
    assert!(error.contains("魔数"), "错误文案缺少魔数说明：{error}");
    assert!(parse_ptable_lenient(&data).is_err());
    assert!(parse_ptable_strict(&data).is_err());
}

#[test]
fn ptable_rejects_invalid_count() {
    // count = 0：引擎会输出 null partitions，前端契约要求数组，因此按无效拒绝。
    let mut zero = fixture("partition.bin");
    zero[4..8].copy_from_slice(&0u32.to_le_bytes());
    let error = parse_ptable(&zero).expect_err("count=0 必须被拒绝");
    assert!(error.contains("条目数"), "错误文案：{error}");
    assert!(parse_ptable_lenient(&zero).is_err());

    // count = 33 > 32：引擎报 Failed to parse partition.bin，本实现同样拒绝。
    let mut too_many = fixture("partition.bin");
    too_many[4..8].copy_from_slice(&33u32.to_le_bytes());
    let error = parse_ptable(&too_many).expect_err("count=33 必须被拒绝");
    assert!(error.contains("条目数"), "错误文案：{error}");
    assert!(parse_ptable_lenient(&too_many).is_err());
}

#[test]
fn ptable_length_rules_match_engine() {
    let data = fixture("partition.bin");

    // 头部不足 8 字节。
    let error = parse_ptable(&data[..4]).expect_err("4 字节必须被拒绝");
    assert!(error.contains("过短"), "错误文案：{error}");

    // count=27 时引擎最小长度 = 8 + 27*68 + 4 = 1848：短表可解析（无 CRC 可校验）。
    let short = &data[..1848];
    let table = parse_ptable(short).expect("1848 字节短表应可解析");
    assert_eq!(table.partitions.len(), 27);
    assert_eq!(table.crc_ok(), None);
    assert_eq!(table.stored_crc, None);
    assert_eq!(
        parse_ptable_lenient(short)
            .expect("lenient")
            .partitions
            .len(),
        27
    );
    // 严格模式要求完整 2188 字节。
    let error = parse_ptable_strict(short).expect_err("严格模式应拒绝短表");
    assert!(error.contains("长度"), "错误文案：{error}");

    // 短 1 字节即失败（1847 < 1848）。
    let error = parse_ptable(&data[..1847]).expect_err("1847 字节必须被拒绝");
    assert!(error.contains("长度"), "错误文案：{error}");
    assert!(parse_ptable_lenient(&data[..1847]).is_err());

    // 截断到 1000 字节失败。
    assert!(parse_ptable(&data[..1000]).is_err());

    // 完整 2188 字节 + 尾部多余字节：引擎忽略，本实现同样接受。
    let mut with_trailing = data.clone();
    with_trailing.extend_from_slice(b"TRAILING");
    let table = parse_ptable(&with_trailing).expect("尾部多余字节应被忽略");
    assert_eq!(table.partitions.len(), 27);
    assert_eq!(table.crc_ok(), Some(true));
}

#[test]
fn ptable_count_controls_output_entries() {
    // count=1 → 仅 1 个条目。
    let mut one = fixture("partition.bin");
    one[4..8].copy_from_slice(&1u32.to_le_bytes());
    let table = parse_ptable_lenient(&one).expect("count=1 应可解析");
    assert_eq!(table.partitions.len(), 1);
    assert_eq!(table.partitions[0].name, "all");

    // count=32 → 32 个条目（27 个真实条目 + 5 个空白条目），与引擎实测一致。
    let mut all = fixture("partition.bin");
    all[4..8].copy_from_slice(&32u32.to_le_bytes());
    let table = parse_ptable_lenient(&all).expect("count=32 应可解析");
    assert_eq!(table.partitions.len(), 32);
    assert_eq!(table.partitions[26].name, "factory_b");
    assert_eq!(table.partitions[27].name, "");
    assert_eq!(table.partitions[27].r#type, "");
    assert_eq!(table.partitions[27].start, 0);
}

#[test]
fn ptable_crc_is_validated_by_default_but_ignored_when_lenient() {
    // 只改存储的 CRC（最后一个字节取反）：默认策略拒绝；宽松策略与引擎一样忽略。
    let mut bad_crc = fixture("partition.bin");
    let last = bad_crc.len() - 1;
    bad_crc[last] ^= 0xff;

    let error = parse_ptable(&bad_crc).expect_err("默认策略必须校验 CRC");
    assert!(error.contains("CRC32"), "错误文案：{error}");
    assert!(error.contains("校验失败"), "错误文案：{error}");
    assert!(parse_ptable_strict(&bad_crc).is_err());

    let table = parse_ptable_lenient(&bad_crc).expect("宽松策略应忽略 CRC");
    assert_eq!(table.partitions.len(), 27);
    assert_eq!(table.crc_ok(), Some(false));
    assert_eq!(
        serde_json::to_value(&table.partitions).unwrap(),
        Value::Array(expected_partitions()),
        "忽略 CRC 时条目应与 oracle 一致"
    );

    // 改动条目数据但保留旧 CRC：引擎实测接受并输出被修改的值；
    // 默认/严格策略因 CRC 不匹配而拒绝，宽松策略与引擎一致。
    let mut mutated = fixture("partition.bin");
    mutated[8 + 48..8 + 52].copy_from_slice(&123_456u32.to_le_bytes());
    let error = parse_ptable(&mutated).expect_err("数据损坏应被 CRC 拦截");
    assert!(error.contains("CRC32"), "错误文案：{error}");
    assert!(parse_ptable_strict(&mutated).is_err());
    let table = parse_ptable_lenient(&mutated).expect("宽松策略应接受旧 CRC 数据");
    assert_eq!(table.partitions[0].start, 123_456);
    assert_eq!(table.crc_ok(), Some(false));
}

// ---------------------------------------------------------------------------
// 固件包：oracle 对拍
// ---------------------------------------------------------------------------

#[test]
fn synthesized_package_matches_oracle_field_for_field() {
    let tmp = write_zip("synthesized", synthesized_entries());
    let preview = open(&tmp).expect("解析合成固件包失败");
    let oracle_value = oracle();

    // 基础字段与现有 open_package 行为一致。
    assert_eq!(preview.path, tmp.path_str());
    assert_eq!(
        preview.name,
        tmp.path.file_name().and_then(|name| name.to_str()).unwrap()
    );
    assert_eq!(
        preview.size_bytes,
        std::fs::metadata(&tmp.path)
            .expect("读取临时 ZIP 元数据失败")
            .len()
    );

    // 产品信息来自 require 命令。
    assert_eq!(preview.product, "arom|arom-tiny");
    assert_eq!(preview.version, "0.5");
    assert_eq!(preview.bootrom_version, "2019.01.15");

    // 命令表/分区表逐项与 oracle 相等（键集合、值、顺序）。
    assert_eq!(preview.commands.len(), 30);
    assert_eq!(preview.partitions.len(), 27);
    assert_matches_oracle(&preview, &oracle_value);
    assert_frontend_contract(&preview, &oracle_value);
}

#[test]
fn real_test_package_matches_oracle() {
    let package = repo_root().join(".probe").join("test_pkg.zip");
    if !package.is_file() {
        eprintln!(
            "跳过真实测试包对比：{} 不存在（仅开发工作区提供）",
            package.display()
        );
        return;
    }

    let preview = open_package(package.to_str().expect("测试包路径应为 UTF-8"))
        .unwrap_or_else(|err| panic!("解析真实测试包失败：{err}"));

    assert_eq!(preview.name, "test_pkg.zip");
    assert_eq!(
        preview.size_bytes,
        std::fs::metadata(&package)
            .expect("读取测试包元数据失败")
            .len()
    );
    assert_eq!(preview.product, "arom|arom-tiny");
    assert_eq!(preview.version, "0.5");
    assert_eq!(preview.bootrom_version, "2019.01.15");
    assert_eq!(preview.commands.len(), 30);
    assert_eq!(preview.partitions.len(), 27);
    assert_matches_oracle(&preview, &oracle());
    assert_frontend_contract(&preview, &oracle());

    // 烧录阶段读取镜像：read_image / read_image_from_command 应返回原始字节。
    let package_str = package.to_str().expect("测试包路径应为 UTF-8");
    let cp_command = preview
        .commands
        .iter()
        .find(|command| command["command"] == "flash" && command["image"] == "cp.bin")
        .expect("oracle 中缺少 flash cp.bin 命令");
    let cp_bytes =
        read_image_from_command(package_str, cp_command).expect("按命令读取 cp.bin 失败");
    assert_eq!(
        cp_bytes.len(),
        3_231_744,
        "cp.bin 原始字节数应与 imageSize 一致"
    );
    assert_eq!(
        read_image(package_str, "cp.bin", None).expect("读取 cp.bin 失败"),
        cp_bytes,
        "read_image 与 read_image_from_command 应读取同一份数据"
    );
    assert_eq!(
        read_image(package_str, "partition.bin", None).expect("读取 partition.bin 失败"),
        fixture("partition.bin"),
        "真实包内的 partition.bin 应与夹具一致"
    );
    let missing =
        read_image(package_str, "does-not-exist.bin", None).expect_err("读取不存在的镜像必须失败");
    assert!(
        missing.contains("缺少镜像文件") && missing.contains("'does-not-exist.bin'"),
        "错误文案：{missing}"
    );

    // 如果工作区里保留了探针捕获的 oracle 原件，再交叉核对一次，防止夹具漂移。
    let probe_oracle = repo_root()
        .join(".probe")
        .join("oracle")
        .join("download_init.json");
    if probe_oracle.is_file() {
        let captured: Value =
            serde_json::from_slice(&std::fs::read(&probe_oracle).expect("读取探针 oracle 失败"))
                .expect("解析探针 oracle 失败");
        assert_eq!(
            oracle()["commands"],
            captured["commands"],
            "tests/fixtures/download_init.json 与 .probe/oracle 不一致"
        );
        assert_eq!(
            oracle()["partitions"],
            captured["partitions"],
            "tests/fixtures/download_init.json 与 .probe/oracle 不一致"
        );
    }
}

// ---------------------------------------------------------------------------
// 固件包：错误路径
// ---------------------------------------------------------------------------

#[test]
fn missing_image_reports_clear_error() {
    // 去掉 cp.bin（flash 命令引用的镜像）。
    let entries: Vec<(String, Vec<u8>)> = synthesized_entries()
        .into_iter()
        .filter(|(name, _)| name != "cp.bin")
        .collect();
    let tmp = write_zip("missing-cp", entries);
    let error = open(&tmp).expect_err("缺少镜像必须失败");
    assert!(
        error.contains("缺少镜像文件") && error.contains("'cp.bin'"),
        "错误文案应指出缺失的镜像：{error}"
    );
    assert!(error.contains("flash"), "错误文案应指出相关命令：{error}");
}

#[test]
fn missing_call_image_reports_clear_error() {
    // 去掉 preboot.img（call 命令引用的镜像）——引擎实测同样会中止整个解析。
    let entries: Vec<(String, Vec<u8>)> = synthesized_entries()
        .into_iter()
        .filter(|(name, _)| name != "preboot.img")
        .collect();
    let tmp = write_zip("missing-preboot", entries);
    let error = open(&tmp).expect_err("缺少 call 镜像必须失败");
    assert!(
        error.contains("缺少镜像文件") && error.contains("'preboot.img'"),
        "错误文案：{error}"
    );
}

#[test]
fn missing_partition_bin_after_commands_reports_clear_error() {
    // 真实 download.json 中 partition.bin 同时被命令引用：先报缺少镜像（与引擎先处理命令一致）。
    let entries: Vec<(String, Vec<u8>)> = synthesized_entries()
        .into_iter()
        .filter(|(name, _)| name != "partition.bin")
        .collect();
    let tmp = write_zip("missing-ptable-via-command", entries);
    let error = open(&tmp).expect_err("缺少 partition.bin 必须失败");
    assert!(
        error.contains("partition.bin"),
        "错误文案应包含 partition.bin：{error}"
    );

    // 命令表不引用 partition.bin 时，错误应明确指出缺少分区表。
    let download = json!([
        { "command": "require", "group": "0", "name": "product", "value": "test|prod" },
        { "command": "call", "group": "0", "image": "preboot.img" }
    ]);
    let entries = vec![
        (
            "download.json".to_string(),
            serde_json::to_vec(&download).unwrap(),
        ),
        ("preboot.img".to_string(), vec![0u8; 16]),
    ];
    let tmp = write_zip("missing-ptable", entries);
    let error = open(&tmp).expect_err("缺少分区表必须失败");
    assert!(
        error.contains("缺少 partition.bin"),
        "错误文案应指出缺少分区表：{error}"
    );
}

#[test]
fn missing_download_json_reports_clear_error() {
    let tmp = write_zip(
        "missing-download-json",
        vec![("partition.bin".to_string(), fixture("partition.bin"))],
    );
    let error = open(&tmp).expect_err("缺少 download.json 必须失败");
    assert!(error.contains("缺少 download.json"), "错误文案：{error}");
}

#[test]
fn invalid_download_json_reports_clear_error() {
    let tmp = write_zip(
        "invalid-json",
        vec![
            ("download.json".to_string(), b"[{ not json".to_vec()),
            ("partition.bin".to_string(), fixture("partition.bin")),
        ],
    );
    let error = open(&tmp).expect_err("非法 JSON 必须失败");
    assert!(
        error.contains("解析 download.json 失败"),
        "错误文案：{error}"
    );
}

#[test]
fn non_array_download_json_reports_clear_error() {
    // 引擎遇到对象形态会卡死（无 DOWNLOAD_INIT 事件）；本实现给出明确错误。
    let tmp = write_zip(
        "object-json",
        vec![
            (
                "download.json".to_string(),
                serde_json::to_vec(&json!({ "commands": [] })).unwrap(),
            ),
            ("partition.bin".to_string(), fixture("partition.bin")),
        ],
    );
    let error = open(&tmp).expect_err("顶层对象必须被拒绝");
    assert!(
        error.contains("顶层必须是 JSON 数组") && error.contains("对象"),
        "错误文案：{error}"
    );

    // 顶层字符串：引擎会按字符遍历，本实现按非法包拒绝。
    let tmp = write_zip(
        "string-json",
        vec![
            ("download.json".to_string(), b"\"hello\"".to_vec()),
            ("partition.bin".to_string(), fixture("partition.bin")),
        ],
    );
    let error = open(&tmp).expect_err("顶层字符串必须被拒绝");
    assert!(error.contains("顶层必须是 JSON 数组"), "错误文案：{error}");
}

#[test]
fn non_object_command_is_rejected() {
    let download = json!([1, 2, 3]);
    let tmp = build_package("non-object-command", &download, &[]);
    let error = open(&tmp).expect_err("非对象命令必须被拒绝");
    assert!(error.contains("第 1 项不是 JSON 对象"), "错误文案：{error}");
}

#[test]
fn unsupported_image_field_types_report_clear_error() {
    // image 为对象：引擎处理线程会卡死；本实现报明确错误（在查找镜像前）。
    let download = json!([
        { "command": "call", "group": "0", "image": { "name": "preboot.img" } }
    ]);
    let tmp = build_package("image-object", &download, &[]);
    let error = open(&tmp).expect_err("image 为对象必须报错");
    assert!(
        error.contains("image 字段类型不受支持"),
        "错误文案：{error}"
    );

    // version-bootrom 为数组：同样报类型错误。
    let download = json!([
        { "command": "call", "group": "0", "image": "preboot.img", "version-bootrom": ["1.2.3"] }
    ]);
    let tmp = build_package("vb-array", &download, &[("preboot.img", &[0u8; 8])]);
    let error = open(&tmp).expect_err("version-bootrom 为数组必须报错");
    assert!(
        error.contains("version-bootrom 字段类型不受支持"),
        "错误文案：{error}"
    );
}

#[test]
fn version_bootrom_prefix_does_not_fall_back_to_root_entry() {
    // 引擎实测：指定 version-bootrom 后只查找 `<version>/<image>`，不会回退到根目录同名条目。
    let download = json!([
        { "command": "call", "group": "0", "image": "preboot.img", "version-bootrom": "1.2.3" }
    ]);
    let tmp = build_package("vb-no-fallback", &download, &[("preboot.img", &[0u8; 8])]);
    let error = open(&tmp).expect_err("缺少带前缀的镜像必须失败");
    assert!(
        error.contains("'1.2.3/preboot.img'"),
        "错误文案应给出带前缀的查找名：{error}"
    );
}

#[test]
fn empty_download_json_is_allowed() {
    // 引擎实测：空数组合法，输出 0 条命令 + 正常分区表。
    let download = json!([]);
    let tmp = build_package("empty-commands", &download, &[]);
    let preview = open(&tmp).expect("空命令表应可解析");
    assert!(preview.commands.is_empty());
    assert_eq!(preview.product, "");
    assert_eq!(preview.version, "");
    assert_eq!(preview.bootrom_version, "");
    assert_eq!(
        serde_json::to_value(&preview.partitions).unwrap(),
        Value::Array(expected_partitions())
    );
}

#[test]
fn headerless_partition_bin_is_reported() {
    // 命令表不引用 partition.bin，但 partition.bin 内容非法 → 报分区表错误。
    let download = json!([
        { "command": "require", "group": "0", "name": "product", "value": "test|prod" }
    ]);
    let tmp = write_zip(
        "bad-ptable",
        vec![
            (
                "download.json".to_string(),
                serde_json::to_vec(&download).unwrap(),
            ),
            ("partition.bin".to_string(), b"not a ptable".to_vec()),
        ],
    );
    let error = open(&tmp).expect_err("非法分区表必须失败");
    assert!(
        error.contains("解析 partition.bin 失败") && error.contains("分区表"),
        "错误文案：{error}"
    );
}

// ---------------------------------------------------------------------------
// 固件包：命令补全规则
// ---------------------------------------------------------------------------

#[test]
fn command_enrichment_matches_engine_rules() {
    // 该用例覆盖真实引擎黑盒实验确认的全部补全规则：
    // - 缺 image → image:null；image:null / "" → 不补 imageSize/version-bootrom；
    // - 非空 image（含数字）→ 补 imageSize（ZIP 未压缩大小，覆盖输入值）与 version-bootrom:null；
    // - 存在 version-bootrom → 按 `<version-bootrom>/<image>` 查找并原样保留该字段（含类型）；
    // - 未知字段/未知命令类型原样保留；image 非空即补全，与命令类型无关；
    // - 缺少 group/weight 等字段不自动补齐；productionOnly 原样保留。
    let download = json!([
        { "command": "require", "group": "0", "name": "product", "value": "test|prod", "type": "value" },
        { "command": "require", "group": "0", "name": "version", "value": "9.9" },
        { "command": "require", "group": "0", "name": "version-bootrom", "value": "2020.01.01" },
        { "command": "progress", "group": "0", "name": "weight", "value": 1000 },
        { "command": "call", "group": "0", "image": "preboot.img" },
        { "command": "call", "group": "0", "image": null },
        { "command": "call", "group": "0", "image": "" },
        { "command": "call", "group": "0", "image": "preboot.img", "version-bootrom": "1.2.3" },
        { "command": "call", "group": "0", "image": 123 },
        { "command": "flash", "group": "2", "image": "cp.bin", "partition": "cp", "weight": 200, "custom": { "nested": [1, 2] }, "foo": "bar" },
        { "command": "flash", "group": "2", "image": "cp.bin", "partition": "cp", "weight": 300, "imageSize": 999999 },
        { "command": "flash", "image": "cp.bin", "partition": "cp", "weight": 400, "version-bootrom": "1.2.3" },
        { "command": "erase", "group": "4", "partition": "nvm", "productionOnly": false, "weight": 500 },
        { "command": "erase", "group": "3", "partition": "fota_param", "weight": 600, "version-bootrom": "1.2.3" },
        { "command": "erase", "group": "6", "image": "fuse.dat", "partition": "flash_nv", "productionOnly": true },
        { "command": "bogus", "group": "1", "image": "preboot.img" },
        { "command": "require", "group": "0", "name": "product", "value": "last|wins" }
    ]);
    let images: Vec<(&str, &[u8])> = vec![
        ("preboot.img", &[0u8; 10]),
        ("cp.bin", &[0u8; 20]),
        ("1.2.3/preboot.img", &[0u8; 30]),
        ("1.2.3/cp.bin", &[0u8; 40]),
        ("123", &[0u8; 50]),
        ("fuse.dat", &[0u8; 60]),
    ];
    let tmp = build_package("enrichment-rules", &download, &images);
    let preview = open(&tmp).expect("解析命令补全用例失败");

    let expected = json!([
        { "command": "require", "group": "0", "image": null, "name": "product", "value": "test|prod", "type": "value" },
        { "command": "require", "group": "0", "image": null, "name": "version", "value": "9.9" },
        { "command": "require", "group": "0", "image": null, "name": "version-bootrom", "value": "2020.01.01" },
        { "command": "progress", "group": "0", "image": null, "name": "weight", "value": 1000 },
        { "command": "call", "group": "0", "image": "preboot.img", "imageSize": 10, "version-bootrom": null },
        { "command": "call", "group": "0", "image": null },
        { "command": "call", "group": "0", "image": "" },
        { "command": "call", "group": "0", "image": "preboot.img", "imageSize": 30, "version-bootrom": "1.2.3" },
        { "command": "call", "group": "0", "image": 123, "imageSize": 50, "version-bootrom": null },
        { "command": "flash", "group": "2", "image": "cp.bin", "imageSize": 20, "partition": "cp", "custom": { "nested": [1, 2] }, "foo": "bar", "version-bootrom": null, "weight": 200 },
        { "command": "flash", "group": "2", "image": "cp.bin", "imageSize": 20, "partition": "cp", "version-bootrom": null, "weight": 300 },
        { "command": "flash", "image": "cp.bin", "imageSize": 40, "partition": "cp", "version-bootrom": "1.2.3", "weight": 400 },
        { "command": "erase", "group": "4", "image": null, "partition": "nvm", "productionOnly": false, "weight": 500 },
        { "command": "erase", "group": "3", "image": null, "partition": "fota_param", "version-bootrom": "1.2.3", "weight": 600 },
        { "command": "erase", "group": "6", "image": "fuse.dat", "imageSize": 60, "partition": "flash_nv", "productionOnly": true, "version-bootrom": null },
        { "command": "bogus", "group": "1", "image": "preboot.img", "imageSize": 10, "version-bootrom": null },
        { "command": "require", "group": "0", "image": null, "name": "product", "value": "last|wins" }
    ]);
    assert_eq!(Value::Array(preview.commands.clone()), expected);

    // require 提取规则：后者覆盖前者。
    assert_eq!(preview.product, "last|wins");
    assert_eq!(preview.version, "9.9");
    assert_eq!(preview.bootrom_version, "2020.01.01");
    // 分区表照常解析（即使命令表没有 partition 命令）。
    assert_eq!(preview.partitions.len(), 27);
}

#[test]
fn commands_keep_download_json_order() {
    let download = json!([
        { "command": "require", "group": "0", "name": "product", "value": "p" },
        { "command": "call", "group": "0", "image": "a.img" },
        { "command": "progress", "group": "0", "name": "weight", "value": 1 },
        { "command": "call", "group": "1", "image": "b.img" }
    ]);
    let tmp = build_package(
        "order",
        &download,
        &[("b.img", &[0u8; 2]), ("a.img", &[0u8; 1])],
    );
    let preview = open(&tmp).expect("解析顺序用例失败");
    let commands: Vec<&str> = preview
        .commands
        .iter()
        .map(|item| item["command"].as_str().unwrap())
        .collect();
    assert_eq!(commands, vec!["require", "call", "progress", "call"]);
    assert_eq!(preview.commands[1]["image"], "a.img");
    assert_eq!(preview.commands[1]["imageSize"], 1);
    assert_eq!(preview.commands[3]["image"], "b.img");
    assert_eq!(preview.commands[3]["imageSize"], 2);
}

#[test]
fn image_lookup_is_case_sensitive_and_exact() {
    // ZIP 条目为 `CP.BIN`，命令引用 `cp.bin`：引擎实测区分大小写。
    let download = json!([
        { "command": "flash", "group": "2", "image": "cp.bin", "partition": "cp", "weight": 1 }
    ]);
    let tmp = build_package("case-sensitive", &download, &[("CP.BIN", &[0u8; 8])]);
    let error = open(&tmp).expect_err("大小写不匹配必须失败");
    assert!(
        error.contains("缺少镜像文件") && error.contains("'cp.bin'"),
        "错误文案：{error}"
    );
}

// ---------------------------------------------------------------------------
// 固件包：CRC 策略、BOM、路径校验
// ---------------------------------------------------------------------------

#[test]
fn package_crc_policy_can_be_relaxed_for_engine_parity() {
    // 完整分区表但 CRC 错误：默认拒绝；显式关闭校验后与引擎一致（接受）。
    let mut table = fixture("partition.bin");
    let last = table.len() - 1;
    table[last] ^= 0xff;

    let download = json!([
        { "command": "require", "group": "0", "name": "product", "value": "test|prod" }
    ]);
    let entries = vec![
        (
            "download.json".to_string(),
            serde_json::to_vec(&download).unwrap(),
        ),
        ("partition.bin".to_string(), table),
    ];
    let tmp = write_zip("bad-ptable-crc", entries);

    let error = open(&tmp).expect_err("默认应校验分区表 CRC");
    assert!(
        error.contains("解析 partition.bin 失败") && error.contains("CRC32"),
        "错误文案：{error}"
    );

    let preview = open_package_with_options(
        tmp.path_str(),
        PackageOptions {
            verify_ptable_crc: false,
        },
    )
    .expect("关闭 CRC 校验后应可解析（与引擎一致）");
    assert_eq!(preview.partitions.len(), 27);
    assert_eq!(
        serde_json::to_value(&preview.partitions).unwrap(),
        Value::Array(expected_partitions())
    );
}

#[test]
fn package_accepts_short_partition_table_without_crc() {
    // count=27 的 1848 字节短表：引擎接受；默认策略在无 CRC 可校验时同样放行。
    let download = json!([
        { "command": "require", "group": "0", "name": "product", "value": "test|prod" }
    ]);
    let entries = vec![
        (
            "download.json".to_string(),
            serde_json::to_vec(&download).unwrap(),
        ),
        (
            "partition.bin".to_string(),
            fixture("partition.bin")[..1848].to_vec(),
        ),
    ];
    let tmp = write_zip("short-ptable", entries);
    let preview = open(&tmp).expect("短分区表应可解析");
    assert_eq!(preview.partitions.len(), 27);
    assert_eq!(
        serde_json::to_value(&preview.partitions).unwrap(),
        Value::Array(expected_partitions())
    );
}

#[test]
fn download_json_bom_is_tolerated() {
    // 引擎实测会因 BOM 报 JSON 语法错误；本实现宽容剥离 UTF-8 BOM（已文档化）。
    let download = json!([
        { "command": "require", "group": "0", "name": "product", "value": "test|prod" }
    ]);
    let mut bytes = Vec::from(&[0xEFu8, 0xBB, 0xBF][..]);
    bytes.extend_from_slice(&serde_json::to_vec(&download).unwrap());
    let entries = vec![
        ("download.json".to_string(), bytes),
        ("partition.bin".to_string(), fixture("partition.bin")),
    ];
    let tmp = write_zip("bom-json", entries);
    let preview = open(&tmp).expect("带 BOM 的 download.json 应可解析");
    assert_eq!(preview.product, "test|prod");
    assert_eq!(preview.commands.len(), 1);
    assert_eq!(preview.partitions.len(), 27);
}

#[test]
fn open_package_path_validation_matches_existing_behavior() {
    // 空路径。
    let error = open_package("   ").expect_err("空路径必须失败");
    assert_eq!(error, "请选择固件包后再打开");

    // 不存在的文件。
    let missing = std::env::temp_dir().join("gb05-forge-definitely-missing-package.zip");
    let error = open_package(missing.to_str().unwrap()).expect_err("不存在的文件必须失败");
    assert!(error.starts_with("固件包不存在："), "错误文案：{error}");

    // 非 .zip 扩展名：即使内容是合法 ZIP 也应被拒绝（与现有 open_package 校验一致）。
    let download = json!([]);
    let entries = package_entries(&download, &[]);
    let tmp = write_zip("wrong-extension", entries);
    let wrong_ext = tmp.path.with_extension("bin");
    std::fs::rename(&tmp.path, &wrong_ext).expect("重命名临时 ZIP 失败");
    let error = open_package(wrong_ext.to_str().unwrap()).expect_err("非 .zip 必须失败");
    assert_eq!(error, "固件包格式不正确：仅支持 .zip 格式的 aboot 发布包");
    let _ = std::fs::remove_file(&wrong_ext);

    // 路径首尾空白会被去除，path 字段记录去除后的路径。
    let tmp = build_package("trim-path", &download, &[]);
    let padded = format!("  {}  ", tmp.path_str());
    let preview = open_package(&padded).expect("带首尾空白的路径应可解析");
    assert_eq!(preview.path, tmp.path_str());
    assert_eq!(
        preview.name,
        tmp.path.file_name().and_then(|name| name.to_str()).unwrap()
    );
}

#[test]
fn non_zip_file_reports_zip_error() {
    let tmp = temp_path("zip");
    std::fs::write(&tmp.path, b"this is definitely not a zip archive").expect("写入伪 ZIP 失败");
    let error = open(&tmp).expect_err("非 ZIP 文件必须失败");
    assert!(
        error.contains("固件包不是有效的 ZIP 文件"),
        "错误文案：{error}"
    );
}

// ---------------------------------------------------------------------------
// 固件包：读取镜像原始字节（read_image / read_image_from_command）
// ---------------------------------------------------------------------------

#[test]
fn read_image_looks_up_root_and_version_bootrom_prefixed_entries() {
    // 同一镜像同时存在于根目录与 `<version-bootrom>/` 前缀目录：按规则精确选择。
    let tmp = write_zip(
        "read-image-keys",
        vec![
            ("preboot.img".to_string(), b"ROOT-IMAGE".to_vec()),
            ("1.2.3/preboot.img".to_string(), b"PREFIXED-IMAGE".to_vec()),
            ("1.2.3/cp.bin".to_string(), b"PREFIXED-CP".to_vec()),
            ("images/logo.bin".to_string(), b"SUBDIR-LOGO".to_vec()),
        ],
    );

    // 根目录镜像：version_bootrom = None。
    assert_eq!(
        read_image(tmp.path_str(), "preboot.img", None).expect("读取根目录镜像失败"),
        b"ROOT-IMAGE".to_vec()
    );
    // 带 version-bootrom 前缀：只读前缀目录里的同名条目。
    assert_eq!(
        read_image(tmp.path_str(), "preboot.img", Some("1.2.3")).expect("读取前缀镜像失败"),
        b"PREFIXED-IMAGE".to_vec()
    );
    // 仅存在于前缀目录的镜像。
    assert_eq!(
        read_image(tmp.path_str(), "cp.bin", Some("1.2.3")).expect("读取前缀 cp.bin 失败"),
        b"PREFIXED-CP".to_vec()
    );
    // 带目录前缀的条目路径原样查找（与 imageSize 的查找规则一致）。
    assert_eq!(
        read_image(tmp.path_str(), "images/logo.bin", None).expect("读取子目录镜像失败"),
        b"SUBDIR-LOGO".to_vec()
    );

    // 缺少前缀时不会回退到根目录（引擎实测行为）。
    let error = read_image(tmp.path_str(), "cp.bin", None).expect_err("根目录无 cp.bin 应失败");
    assert!(
        error.contains("缺少镜像文件") && error.contains("'cp.bin'"),
        "错误文案：{error}"
    );

    // 完全不存在的镜像。
    let error = read_image(tmp.path_str(), "nope.img", None).expect_err("不存在的镜像应失败");
    assert!(
        error.contains("缺少镜像文件") && error.contains("'nope.img'"),
        "错误文案：{error}"
    );

    // 空前缀（Some("")）与引擎一致：拼成 "/<image>"，不会命中原条目。
    let error =
        read_image(tmp.path_str(), "preboot.img", Some("")).expect_err("空前缀应查不到条目");
    assert!(error.contains("'/preboot.img'"), "错误文案：{error}");

    // 空镜像名。
    let error = read_image(tmp.path_str(), "", None).expect_err("空镜像名应失败");
    assert!(error.contains("镜像文件名为空"), "错误文案：{error}");
}

#[test]
fn read_image_does_not_fall_back_to_root_when_prefix_is_set() {
    // 引擎实测：指定 version-bootrom 后只查找 `<version-bootrom>/<image>`；
    // 即使根目录存在同名条目也不会回退。
    let tmp = write_zip(
        "read-image-no-fallback",
        vec![("preboot.img".to_string(), b"ROOT-ONLY".to_vec())],
    );
    assert_eq!(
        read_image(tmp.path_str(), "preboot.img", None).expect("根目录条目应可读取"),
        b"ROOT-ONLY".to_vec()
    );
    let error = read_image(tmp.path_str(), "preboot.img", Some("9.9"))
        .expect_err("前缀目录缺失时不得回退到根目录");
    assert!(
        error.contains("缺少镜像文件") && error.contains("'9.9/preboot.img'"),
        "错误文案应给出带前缀的查找名：{error}"
    );
}

#[test]
fn read_image_validates_package_path() {
    // 空路径 / 不存在 / 非 .zip：与 open_package 的校验一致。
    let error = read_image("   ", "cp.bin", None).expect_err("空路径应失败");
    assert_eq!(error, "请选择固件包后再打开");

    let missing = std::env::temp_dir().join("gb05-forge-definitely-missing-read-image.zip");
    let error =
        read_image(missing.to_str().unwrap(), "cp.bin", None).expect_err("不存在的固件包应失败");
    assert!(error.starts_with("固件包不存在："), "错误文案：{error}");

    let tmp = write_zip(
        "read-image-ext",
        vec![("cp.bin".to_string(), b"DATA".to_vec())],
    );
    let wrong_ext = tmp.path.with_extension("bin");
    std::fs::rename(&tmp.path, &wrong_ext).expect("重命名临时 ZIP 失败");
    let error =
        read_image(wrong_ext.to_str().unwrap(), "cp.bin", None).expect_err("非 .zip 路径应失败");
    assert_eq!(error, "固件包格式不正确：仅支持 .zip 格式的 aboot 发布包");
    let _ = std::fs::remove_file(&wrong_ext);
}

#[test]
fn read_image_from_command_uses_command_image_and_version_bootrom() {
    let download = json!([
        { "command": "call", "group": "0", "image": "preboot.img", "version-bootrom": "1.2.3" },
        { "command": "flash", "group": "2", "image": "cp.bin", "partition": "cp", "weight": 1 },
        { "command": "erase", "group": "4", "partition": "nvm", "productionOnly": true, "weight": 2 },
        { "command": "call", "group": "1", "image": null }
    ]);
    let images: Vec<(&str, &[u8])> = vec![
        ("1.2.3/preboot.img", b"PREFIXED-PREBOOT"),
        ("cp.bin", b"ROOT-CP"),
    ];
    let tmp = build_package("read-image-command", &download, &images);
    let preview = open(&tmp).expect("解析读取镜像用例失败");

    // 带 version-bootrom 的命令：读取 `<version-bootrom>/<image>`。
    assert_eq!(
        read_image_from_command(tmp.path_str(), &preview.commands[0])
            .expect("按命令读取带前缀镜像失败"),
        b"PREFIXED-PREBOOT".to_vec()
    );
    // 普通 flash 命令：读取根目录镜像。
    assert_eq!(
        read_image_from_command(tmp.path_str(), &preview.commands[1])
            .expect("按命令读取 cp.bin 失败"),
        b"ROOT-CP".to_vec()
    );
    // 与直接调用 read_image 的结果一致（共用同一查找键规则）。
    assert_eq!(
        read_image(tmp.path_str(), "preboot.img", Some("1.2.3")).expect("read_image 读取失败"),
        b"PREFIXED-PREBOOT".to_vec()
    );
    assert_eq!(
        read_image(tmp.path_str(), "cp.bin", None).expect("read_image 读取失败"),
        b"ROOT-CP".to_vec()
    );

    // erase 命令没有 image（补全为 null）：报「没有可读取的镜像」。
    let error = read_image_from_command(tmp.path_str(), &preview.commands[2])
        .expect_err("无镜像命令应失败");
    assert!(error.contains("没有可读取的镜像"), "错误文案：{error}");
    let error = read_image_from_command(tmp.path_str(), &preview.commands[3])
        .expect_err("image:null 命令应失败");
    assert!(error.contains("没有可读取的镜像"), "错误文案：{error}");

    // 命令对象里的 image / version-bootrom 类型非法时给出类型错误。
    let error = read_image_from_command(
        tmp.path_str(),
        &json!({ "command": "call", "image": { "path": "x" } }),
    )
    .expect_err("image 为对象应失败");
    assert!(
        error.contains("image 字段类型不受支持"),
        "错误文案：{error}"
    );
    let error = read_image_from_command(
        tmp.path_str(),
        &json!({ "command": "call", "image": "cp.bin", "version-bootrom": ["1.2.3"] }),
    )
    .expect_err("version-bootrom 为数组应失败");
    assert!(
        error.contains("version-bootrom 字段类型不受支持"),
        "错误文案：{error}"
    );
}

// ---------------------------------------------------------------------------
// 其余行为：product 提取
// ---------------------------------------------------------------------------

#[test]
fn require_values_handle_missing_and_non_string_values() {
    // version 用数字、bootrom 用布尔：与现有 extract_require_values 行为一致（转字符串）；
    // 缺省项为空字符串。
    let download = json!([
        { "command": "require", "group": "0", "name": "product", "value": "arom|arom-tiny" },
        { "command": "require", "group": "0", "name": "version", "value": 5 },
        { "command": "require", "group": "0", "name": "version-bootrom", "value": true },
        { "command": "require", "group": "0", "name": "other", "value": "ignored" }
    ]);
    let tmp = build_package("require-values", &download, &[]);
    let preview = open(&tmp).expect("解析 require 用例失败");
    assert_eq!(preview.product, "arom|arom-tiny");
    assert_eq!(preview.version, "5");
    assert_eq!(preview.bootrom_version, "true");

    // 完全没有 require 命令时全部为空字符串。
    let tmp = build_package("no-require", &json!([]), &[]);
    let preview = open(&tmp).expect("解析空命令表失败");
    assert_eq!(preview.product, "");
    assert_eq!(preview.version, "");
    assert_eq!(preview.bootrom_version, "");
}

#[test]
fn fixtures_on_disk_are_consistent() {
    // 防止夹具被误改：oracle 的 commands/partitions 数量与关键值固定。
    let oracle_value = oracle();
    assert_eq!(expected_commands().len(), 30);
    assert_eq!(expected_partitions().len(), 27);
    assert_eq!(oracle_value["event"], 1);
    assert_eq!(fixture("partition.bin").len(), 2188);
    // 真实 download.json 能被解析为数组，且与 oracle 命令数一致。
    let download: Value = serde_json::from_slice(&fixture("download.json")).unwrap();
    assert_eq!(download.as_array().unwrap().len(), 30);
}
