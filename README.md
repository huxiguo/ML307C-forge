# GB05 Forge · Aboot 烧录工作台

> 选一个固件 ZIP，点一下开始，剩下的交给它。
>
> 基于 ASR Aboot 烧录引擎（`aboot.dll`）的现代化桌面烧录工具。Tauri 2 + Vue 3 + TypeScript。

![界面预览](docs/screenshots/ui-running.png)

## 特性

- **两步操作**：选择固件 ZIP → 点击开始烧录；设备进入下载模式后自动接管，无需手点连接。
- **现代化 UI**：暗色「熔炉」主题、玻璃质感面板、渐变主按钮、分区比例图、克制的动效。
- **清晰日志**：分级着色（信息 / 成功 / 警告 / 错误 / 调试）、按 COM 标记来源、搜索与级别过滤、自动滚动、复制、导出 `.log`。
- **专业控制**：开发模式勾选烧录命令分组（组联动、组 0 强制、`productionOnly` 锁定）、USB/UART 模式、AT 回退、完成后重启、波特率、保存日志。
- **多设备**：USB 多台设备并行烧录（每台独立进度与状态），支持保存 USB 端口顺序（training.json）。
- **真实引擎**：直接调用 ASR 官方 `aboot.dll`（与参考工具同一引擎、同一协议：BootROM → preboot → flasher 三段接力，按分区表擦→写→验），不是模拟。
- **引擎进程隔离**：厂商引擎运行在独立的 `--engine-host` 子进程里，即使引擎异常也不会拖垮界面；主进程通过 JSON Lines 管道通信。
- **浏览器预览**：无 Tauri 环境下也可打开 UI，使用模拟引擎演示完整烧录流程（`?demo=running`）。

## 快速开始

### 环境

- Windows 10/11 x64
- Node.js ≥ 20、pnpm ≥ 9
- Rust ≥ 1.94（MSVC toolchain）、Tauri 2 构建依赖（WebView2 Runtime）

### 开发运行

```powershell
pnpm install
pnpm tauri dev
```

### 构建安装包

```powershell
pnpm tauri build
```

产物：

- MSI：`src-tauri/target/release/bundle/msi/GB05 Forge_1.0.0_x64_en-US.msi`
- NSIS 安装包：`src-tauri/target/release/bundle/nsis/GB05 Forge_1.0.0_x64-setup.exe`
- 便携版：把 `gb05-forge.exe` 与 `resources/` 目录放在同一文件夹即可直接运行（无需安装）；
  本机已生成示例 `release/GB05-Forge-1.0.0/`（引擎 DLL、USB 驱动已包含在 `resources/`）。
- 安装包/便携版运行时都会启动 `--engine-host` 引擎宿主子进程（无窗口），任务管理器中会看到
  两个 `gb05-forge.exe`，属正常现象。

### 浏览器预览（模拟引擎）

```powershell
pnpm dev
# http://localhost:1420/
# http://localhost:1420/?demo=ready
# http://localhost:1420/?demo=running
```

## 部署到一台全新电脑

新电脑**不需要事先安装 ASR 驱动，也不需要事先有 `aboot.dll`**：烧录引擎 DLL 与 USB 驱动
都放在本安装包内（安装后位于应用目录的 `resources\` 下），程序启动时自动加载引擎；
驱动在首次使用时通过应用内的「驱动」按钮安装一次即可，之后不再需要。也不需要安装 ASR
原版烧录工具、Node.js、Python、VC++ 运行库等任何东西。

1. **安装应用**：用 `GB05-Forge-1.0.0-x64-setup.exe`（约 4.2 MB，NSIS）。
   Windows 11 自带 WebView2；Windows 10 正常更新过也自带，若确实缺失，安装器会联网自动补齐
   （只需能上网，不用手动装）。
2. **首次安装 USB 驱动（仅一次，需要管理员）**
   设备按住下载键上电 → 插入电脑 → 打开应用右上角「驱动」→ 在 ASR 驱动安装器里点安装
   （会弹出 UAC）→ 安装完成后重新插拔设备。
   设备管理器出现 `ASR Serial Download Device (COMx)` 即驱动成功。
   > 驱动已通过 Microsoft WHQL 签名，可在 Secure Boot / 内存完整性开启的 Windows 10/11 上安装。
   > 也可以先把 `resources\drivers\DrvInstaller_x64.exe` 单独拷到目标电脑安装，再装本应用。
3. **开始烧录**：选择固件 ZIP → 点「开始烧录」→ 按提示让设备进入下载模式。

注意事项：

- 系统要求：**Windows 10 / 11 x64**（不支持 32 位系统、Windows 7/8）。
- 唯一硬性门槛是**管理员权限**：驱动安装需要写系统驱动库；没有管理员的管控电脑无法识别烧录口。
- 应用与安装包**未做代码签名**，新电脑首次运行可能被 SmartScreen 拦截：
  点「更多信息 → 仍要运行」即可；企业批量部署建议使用组策略放行或购买代码签名证书。
- 安全软件（360/火绒等）可能提示「驱动安装」或「程序自我启动」，均属正常，请放行。
- 安装包建议用 NSIS（默认按当前用户安装，应用安装本身不需要管理员）；MSI 为 per-machine 安装。

## 使用说明

1. **首次使用：安装 USB 驱动**
   设备进入下载模式后，电脑应出现 `ASR Serial Download Device` 串口。
   若未识别，点击界面顶部「驱动」按钮运行 `DrvInstaller_x64.exe`（随应用附带）。
2. **选择固件包**：点击「选择 ZIP 包」或把 `.zip` 拖进窗口。
   解析成功后会显示产品、版本、BootROM 版本、命令清单与分区布局。
3. **点击「开始烧录」**：引擎开始监听串口。
4. **让设备进入下载模式**：按住 `USB_DOWNLOAD`（或 `UART_DOWNLOAD`）键不松，同时上电 / 复位。
   工具识别到 COM 口后会自动启用并开始写入；日志里能看到 `new device arrived`、`enabling device`、`fire device`、逐分区 `Erasing / Writing / OK`。
5. **完成后**：设备状态变为「已完成」，日志出现 `all finished. total time: xx.xxx s`。
   若勾选「完成后重启」，设备会自动重启进入系统。

> 不想按键？勾选「AT 回退」后，工具会向已开机的设备发送 `AT$MYDOWNLOAD=1`（或 `AT+QDOWNLOAD=1`）尝试让设备自行重启进入下载模式。

## 选项说明

| 选项 | 默认 | 说明 |
| --- | --- | --- |
| 生产模式 | 关 | 执行全部命令（含 `productionOnly`），日志按生产模式处理；开发模式可勾选命令分组。 |
| 仅 USB 设备 | 开 | 只监听 USB 虚拟串口；关闭后也监听 UART 真实串口。 |
| 自动启用 USB | 开 | 设备出现后自动接管烧录；关闭后需在设备卡片上手动点「启用」。 |
| AT 回退 | 关 | 对已开机设备发送 AT 命令尝试进入下载模式。 |
| 完成后重启 | 关 | 烧录成功后自动复位设备。 |
| 波特率 | 115200 | UART 模式使用；USB 模式自动适配。 |
| 显示日志 | 开 | 关闭后日志控制台不追加新日志（不影响引擎）。 |
| 保存日志 | 关 | 会话结束后把日志保存为 `.log` 文件。 |

**烧录清单勾选规则**（开发模式）：
- 组 `0`（BootROM 探测、preboot/flasher 引导、分区表下发）强制执行，不可取消；
- `productionOnly` 命令（如 `nvm`、`factory_a/b`、`fuse` 等）在开发模式下锁定不执行，避免误擦出厂校准区；
- 其余命令按分组联动，未勾选的分组会以 `disabledGroups` 传给引擎。

## 界面结构

```
┌──────────────────────────────────────────────────────────────────────┐
│ GB05 FORGE  烧录工作台                引擎状态 · 驱动 · 版本          │
├───────────────┬──────────────────────────────────────────────────────┤
│ 固件包         │ 烧录舞台：阶段、全局进度、开始/停止、设备卡片         │
│ 烧录设置       │ Tabs：烧录清单 | 分区布局                            │
├───────────────┴──────────────────────────────────────────────────────┤
│ 运行日志：级别过滤 · 搜索 · 自动滚动 · 复制 · 导出 · 展开              │
└──────────────────────────────────────────────────────────────────────┘
```

- **分区布局**：按 `partitions` 事件中的真实地址/容量绘制 16MB Flash 比例图，悬停查看起止地址。
- **设备卡片**：显示 COM、顺序、状态（连接中 / 在线 / 烧录中 / 已完成 / 失败）、单设备进度与总进度。
- **日志级别**：`failed/error` → 错误；`WARN` → 警告；`successfully/OKAY/all finished` → 成功；`#=>`/preboot/flasher → 调试；其它 → 信息。

| 固件就绪 | 烧录完成 |
| --- | --- |
| ![就绪](docs/screenshots/ui-ready.png) | ![完成](docs/screenshots/ui-success.png) |

| 分区布局 | 日志展开 |
| --- | --- |
| ![分区](docs/screenshots/ui-partitions.png) | ![日志](docs/screenshots/ui-log-expanded.png) |

## 技术架构

```
src/                        Vue 3 前端（App、组件、设计系统、bridge、mock 引擎）
src/lib/bridge.ts           Tauri IPC / 浏览器 mock 统一接口
src-tauri/src/lib.rs        Tauri 命令、事件映射、引擎宿主启动/退出
src-tauri/src/engine_client.rs  主进程侧的引擎宿主客户端（JSON Lines 管道）
src-tauri/src/engine_host.rs    --engine-host 子进程：加载 aboot.dll、执行命令
src-tauri/src/engine.rs     aboot.dll 的 FFI 封装（LoadLibraryW + GetProcAddress + 回调）
src-tauri/resources/        aboot.dll、USB 驱动、SDK 头文件
docs/engine-integration.md  引擎 API / 事件 / 数据结构契约
```

为什么要单独进程？实测：在 Tauri/WebView2 进程内调用 `aboot_engine_init()`，厂商 DLL
的内部工作线程会触发 `STATUS_ACCESS_VIOLATION`；同样的调用在普通 GUI/控制台进程中稳定。
因此主进程通过 `gb05-forge.exe --engine-host` 拉起一个无窗口子进程，由它独占引擎，
主进程只负责 UI 与事件转发。这样也天然具备崩溃隔离与干净退出。

事件流：

```
aboot.dll 回调(JSON) ──► engine-host 进程 stdout
        ──► engine_client（主进程读取线程）──► app.emit("aboot-event")
        ──► 前端事件总线
              ├─ log → 日志控制台
              ├─ device-new/change → 设备卡片
              ├─ download-start/stop → 状态机
              └─ engine-down → 引擎异常提示 + 状态刷新
```

- 回调在引擎原生线程触发；宿主进程立即写管道，主进程读取线程只做解析与转发，不阻塞。
- `open_package` 通过宿主调用 `aboot_download_init` 并等待 `DOWNLOAD_INIT` 事件（commands + partitions），用于展示烧录清单与分区布局。
- 进度：设备事件 `progress` 为累计权重，UI 用 `progress / Σ选中步骤 weight` 换算百分比。
- 引擎 DLL 加载顺序、事件字段等细节见 [`docs/engine-integration.md`](docs/engine-integration.md)。

## 常见问题

**Q：提示「引擎未加载 / 未找到 aboot.dll」？**
确认 `src-tauri/resources/aboot.dll` 存在（dev 模式），或安装包目录下的 `resources\aboot.dll`。也可用环境变量 `GB05_ABOOT_DLL` 指定官方工具中的 DLL 路径；本机还会兜底查找 `D:\hardware_dev_app\aboot-tools-2021.04.06-win-x64\aboot.dll`。

**Q：设备管理器里出现未知 USB 设备？**
安装驱动：`src-tauri/resources/drivers/DrvInstaller_x64.exe`（或界面顶部「驱动」按钮），完成后重新插拔设备。

**Q：点了开始但一直等待设备？**
- 确认设备已按住下载键再上电/复位；
- 确认「仅 USB 设备」/波特率与接线方式匹配；
- 已开机设备可尝试勾选「AT 回退」；
- 查看日志是否有 `Open (SetCommState): Access denied`（串口被其它工具占用）。

**Q：烧录失败怎么办？**
日志中 `FAILED` / `Access denied` / `verify failed` 会以红色显示。确认设备供电稳定、USB 线缆质量、串口未被其它软件占用后，重新点「开始烧录」即可；引擎会重启会话。

**Q：能否同时烧多台？**
可以。多台设备接入后每台显示独立卡片与进度；量产场景可用「保存端子顺序」固定 COM 顺序（写入 `training.json`）。

**Q：任务管理器里为什么有两个 `gb05-forge.exe`？**
一个是主界面进程，另一个是 `--engine-host` 引擎宿主进程（无窗口），用于隔离厂商引擎。关闭应用时两者会一起退出；安装包无需额外文件。

**Q：提示「引擎进程已退出」？**
宿主进程异常退出（例如 DLL 被替换、权限问题）。界面会提示并允许重新检测；若反复出现，请查看应用日志中的 `[engine-host]` 行，或设置 `GB05_ABOOT_DLL` 指向正确的 x64 `aboot.dll` 后重启应用。

## 开发与验证

```powershell
pnpm build                          # 前端类型检查 + 构建
cd src-tauri; cargo build           # Rust 后端
cargo test --lib                    # 单元测试（事件契约 / 序列化）
cargo test --test engine_selftest -- --ignored --nocapture        # 直接 FFI + 真实 DLL 自测
cargo test --test engine_host_selftest -- --ignored --nocapture   # 宿主进程 + 客户端全链路自测
```

自测需要环境变量（示例路径为本机参考工具解包位置）：

```powershell
$env:ABOOT_DLL = "D:\hardware_dev_app\gb05-forge\src-tauri\resources\aboot.dll"
$env:ABOOT_PKG = "D:\hardware_dev_app\gb05-forge\.probe\test_pkg.zip"
```

> `engine_host_selftest` 会使用 `cargo test` 构建出的应用 exe（`CARGO_BIN_EXE_gb05-forge`）作为宿主进程，无需手动启动应用。
> `.probe/` 为本地分析/联调目录（已 gitignore），不参与打包。

## 致谢与声明

- 烧录协议、`aboot.dll`、USB 驱动来自 ASR Micro（翱捷科技）Aboot Tools 2021.04.06 官方发行包，版权归原作者所有（`aboot.h` 声明 GPLv2）。
- 本项目的 UI、Tauri 集成、日志与交互为重新设计实现；烧录原理图解见参考工具目录下 `aboot烧录原理图解.html`。
- 烧录有风险：请使用官方发布包，勿在烧录过程中断电。
