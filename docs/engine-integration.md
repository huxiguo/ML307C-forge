# GB05 Forge · 原生烧录引擎集成说明

> 本文档面向开发者，说明 GB05 Forge 如何用纯 Rust 实现 ASR Aboot 烧录协议、
> 引擎如何与 Tauri 主进程/前端通信，以及事件、命令和线程模型。
>
> 协议细节见 [`docs/protocol.md`](protocol.md)。从 2026-12 起，项目**不再加载
> `aboot.dll`**，也不依赖 `adownload.exe`。`resources/sdk/` 中的 `aboot.h`/`aboot.def`
> 仅作为历史参考保留，不参与编译或打包。

## 1. 背景

- 原参考工具：`D:\hardware_dev_app\aboot-tools-2021.04.06-win-x64\`（NW.js 应用）。
  其烧录核心为 `aboot.dll`（内部是 `libaboot` 协议栈：SMUX 串口传输 + 类 fastboot
  命令 + 包解析 + sparse 切块）。
- 本项目完整重写了该协议栈（`src-tauri/src/` 下的 `smux` / `serial` / `fastboot` /
  `session` / `package` / `ptable` / `sparse` / `engine`），并通过逆向分析、
  官方工具运行日志、探针实测与 oracle 对比来保持行为一致。
- UI、Tauri 集成、日志与交互仍为重新设计实现；前端契约与旧版保持一致，只是把
  `dllPath` 字段换成了 `enginePath`（内置引擎显示名）。

## 2. 模块结构

| 文件 | 职责 |
|---|---|
| `src-tauri/src/events.rs` | 全局事件监听器与 event 0/2/3/4/5/6 JSON 构造 |
| `src-tauri/src/serial.rs` | 串口枚举（`PortInfo`/`list_ports`/`locationInfo`）、`TransportIo`、真实串口 `SerialTransport`、内存管道 `MemoryPort`/`memory_pair` |
| `src-tauri/src/smux.rs` | SMUX 帧编解码、前导握手状态机、读线程 `SmuxConnection`、`fastboot::Link` 适配 `SmuxLink`、`MockSmuxDevice` |
| `src-tauri/src/fastboot.rs` | 类 fastboot 命令/响应客户端（`getvar`/`download`/`complete`/`go`、`INFO`/`PROG`/`FAIL`/`DATA` 解析、超时；`complete` 后以原始 `AT+RESET\r\n` 实验重启并用端口断开确认） |
| `src-tauri/src/session.rs` | 命令过滤与进度权重（`build_plan`）、命令执行器（`execute_plan`）、单设备会话生命周期（`run_session`） |
| `src-tauri/src/package.rs` | ZIP 固件包解析、`image`/`imageSize`/`version-bootrom` 补全、镜像读取 |
| `src-tauri/src/ptable.rs` | BTPA 分区表解析与 CRC 校验 |
| `src-tauri/src/sparse.rs` | Android sparse 构建 + 按 `max-download-size` resparse 切块 |
| `src-tauri/src/engine.rs` | 引擎公开 API、设备监听线程、自动/手动启用、AT 回退、会话管理、启停与事件 |
| `src-tauri/src/engine_host.rs` | `--engine-host` 子进程主循环（JSON Lines 协议） |
| `src-tauri/src/engine_client.rs` | 主进程侧宿主客户端（spawn、管道、请求/响应、事件转发） |
| `src-tauri/src/lib.rs` | Tauri 命令、事件映射 `map_event`、启动/退出 |
| `src-tauri/src/main.rs` | `--engine-host` 参数分发 |

## 3. 进程模型

引擎仍然运行在独立宿主进程中（`gb05-forge.exe --engine-host`），目的已变为**隔离串口/
设备线程与 WebView2 UI**（设备异常、驱动问题不会影响界面），而不是规避 DLL 崩溃。

```
gb05-forge.exe（主进程，WebView2）
  └─ spawn: gb05-forge.exe --engine-host（无窗口子进程）
        └─ engine::init() → 设备监听线程 + 每设备会话线程
  主进程 ⇄ 子进程：stdin/stdout JSON Lines
```

JSON Lines 协议：

- 宿主启动成功：`{"type":"ready","ok":true,"enginePath":"内置 Aboot 协议引擎（原生）"}`；
  失败：`{"type":"ready","ok":false,"error":"..."}` 后退出。
- 事件：`{"type":"event","data":<引擎原始回调 JSON>}`。
- 主进程请求：`{"id":<u64>,"cmd":"open_package","path":"..."}`。
- 宿主响应：`{"type":"response","id":<u64>,"ok":true,"data":...}` 或 `ok:false,error:"..."`。
- 命令集：`status` / `open_package` / `start_download(options)` / `stop_download` /
  `enable_device(path)` / `get_trainings` / `exit`。

诊断开关：`GB05_DISABLE_ENGINE=1` 跳过引擎启动（只排查 UI 时使用）。
宿主进程名与主进程相同，任务管理器可见两个 `gb05-forge.exe`（其中一个无窗口）。

## 4. Tauri 命令与前端契约

`lib.rs` 暴露：

| 命令 | 说明 |
|---|---|
| `engine_status` | 返回 `EngineStatus { loaded, enginePath, error }` |
| `open_package(path)` | 解析固件包，返回 `{path,name,sizeBytes,product,version,bootromVersion,commands,partitions}` |
| `start_download(options)` | 启动监听/烧录（`StartOptions`，camelCase） |
| `stop_download()` | 停止并清理（幂等） |
| `enable_device(path)` | 手动启用某端口 |
| `get_trainings()` | 触发 event 4（端口顺序） |
| `write_text_file` / `driver_info` | 日志导出 / USB 驱动信息 |

`StartOptions` 字段：`baudRate`、`usbOnly`、`usbAutoEnable`、`atFallback`、`reboot`、
`autoBoot`、`productionMode`、`enableOnce`、`disabledGroups`。

事件映射（`lib.rs::map_event`）：

| event | 前端 kind |
|---|---|
| 0 | `log`（`message` + `locationInfo`） |
| 2 / 3 | `download-start` / `download-stop` |
| 4 | `trainings` |
| 5 / 6 | `device-new` / `device-change` |
| 其他（如未知） | `unknown`（前端忽略） |

说明：

- 本引擎**不发送 event 1**（DOWNLOAD_INIT）；`open_package` 直接返回 commands/partitions。
- `DEVICE_NEW`/`DEVICE_CHANGE` 负载包含 `path, order, status, enabled, progress,
  locationInfo, triggered, vendorId, productId, displayName, description`；前端用
  `locationInfo || path` 作为设备 id，`progress` 为累计权重。
- `get_trainings` 只返回已分配顺序（`order > 0`）的设备。

## 5. 线程模型与生命周期

```
start_download
  ├─ 重新解析固件包（失败则返回错误）
  ├─ 置 running=true，清空设备/会话
  ├─ 启动 gb05-device-watcher（每 300ms 枚举串口）
  └─ 返回；后续全部通过事件上报

watcher
  ├─ 串口候选筛选：ASR 描述符准入；未知端口先做 SMUX 握手
  ├─ 仅已识别设备 → DEVICE_NEW + 日志；按选项决定 AutoEnable
  ├─ 端口消失 → 通知会话 stop + OFFLINE 事件 + 移出设备表
  └─ 回收已结束的会话线程（session_active=false）

enable_internal(path)
  ├─ 校验运行状态/通道选项；分配 order；标记 CONNECTING
  ├─ AT 口 + atFallback → gb05-at-<path> 线程发 AT 命令
  └─ 否则 → gb05-session-<path> 线程 run_session：
        开串口 → 日志 → 握手（6s 超时，失败重试）→ RUNNING
        → execute_plan → complete → raw AT+RESET + disconnect observed / go → SUCCEEDED/FAILED

stop_download
  ├─ 置 running=false，取走 watcher/会话/设备
  ├─ 停止并 join watcher；通知会话 stop 并最多等 2s
  ├─ 输出停止日志 → event 3 → 设备 OFFLINE 事件 → 清理日志
  └─ 返回（幂等）
```

- 会话线程在 `stop` 时静默退出（不额外发 FAILED）；停止/离线事件由引擎统一发。
- 串口断开/协议错误：会话置 `FAILED` 并记录 `failed: ...`；端口消失时 watcher 置 `OFFLINE`。
- 支持多设备并行；每设备独立会话线程、独立进度。
- `enable_device` 手动启用对已启用/进行中的设备是幂等的；`usbOnly=true` 时拒绝非 USB 端口；
  AT 口未开 `atFallback` 时返回明确指引。
- AT 回退：发送 `AT$MYDOWNLOAD=1\r\n` 与 `AT+QDOWNLOAD=1\r\n`，等待重新枚举；4s 后原端口仍存在则恢复 `ONLINE`。

## 6. 测试与验证

```powershell
pnpm build                                  # 前端类型检查 + 构建
cd src-tauri
cargo check                                 # Rust 后端
cargo test                                  # 全部 Rust 测试（lib + 集成 + doctest）
```

测试组成：

| 测试 | 覆盖 |
|---|---|
| `cargo test --lib` | 63 项：事件契约、序列化、fastboot 协议解析、命令过滤/权重（含真实包权重校验）、ptable、SMUX 编解码与握手状态机、串口内存管道等 |
| `tests/package_parse.rs` | 34 项：ZIP 解析、命令补全、`partition.bin`、与 oracle（命令/分区逐字段）对比、`read_image` |
| `tests/sparse_build.rs` | 16 项：sparse/resparse 不变量、真实镜像、旧包 3 块 trace 对齐 |
| `tests/smux_codec.rs` | 23 项：帧编码向量、精确握手字节序列、MTU 切块、转义、链路丢失、mock 设备、FastbootClient 往返 |
| `tests/flash_session.rs` | 1 项端到端：内存模拟设备 + 完整会话（require/progress/call/partition/flash 多块/erase/complete，随后校验原始 `AT+RESET\r\n` 写入及端口断开确认，并核对命令流、数据长度、进度、事件） |
| `tests/native_engine.rs` | 1 项：引擎 API 全生命周期（init/status/open_package/start/get_trainings/enable/stop/shutdown + 事件） |
| `tests/engine_host.rs` | 1 项：真实 `gb05-forge.exe --engine-host` 子进程 + `engine_client` JSON Lines 往返 |
| doctest | package / smux 示例 |

`.probe/` 为本地逆向分析/探针目录（已 gitignore，不提交、不打包）；测试夹具位于
`src-tauri/tests/fixtures/`，可在干净 checkout 下运行。

**未完成/待硬件验证**：本开发机无 ASR 设备，真实设备的时序、AT 回退、多设备并行、
`fuse`、旧版分区表/旧包兼容等需要在硬件上最终确认。详见 `docs/protocol.md` §8。

## 7. 资源与打包

- `src-tauri/tauri.conf.json` 只打包 `resources/drivers/**/*`（MUSBSer 驱动与安装器）；
  **不再打包 `aboot.dll`**。
- 应用运行时不再需要 `aboot.dll`、`GB05_ABOOT_DLL` 或 ASR 原版工具。
- `resources/sdk/aboot.h`、`aboot.def` 为历史参考文件，保留在仓库中但不参与构建/打包。
- 浏览器模式（无 Tauri）使用 `src/lib/mock-engine.ts` 模拟引擎事件，便于 UI 开发/演示；
  截图与 `?demo=...` 预览均为模拟数据。
- 便携版（`release/` 为本地构建产物、gitignore）：只需 `gb05-forge.exe` 与 `resources/`；
  不再需要厂商 DLL。
