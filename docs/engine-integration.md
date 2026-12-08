# GB05 Forge · Aboot 烧录引擎接入说明

> 本文档面向开发者，说明本项目如何调用 ASR Aboot 烧录引擎（`aboot.dll`），
> 以及参考工具的事件模型、JSON 结构与 UI 行为。实现代码与本文档保持一致。

## 0. 背景

- 参考工具：`D:\hardware_dev_app\aboot-tools-2021.04.06-win-x64\`（NW.js 应用，UI 在 `aboot.exe` 内嵌 zip 中）。
- 烧录核心：`aboot.dll`（x86_64，导出 C API）；参考 UI 通过 `node_modules/engine/build/addon.node` 包装它。
- 本项目（Tauri 2 + Vue 3）直接以 C ABI 调用 `aboot.dll`，不依赖 Node/NW.js。
- 引擎 DLL 已复制到：`src-tauri/resources/aboot.dll`（随应用打包）。
- 原始头文件/导出表：`src-tauri/resources/sdk/aboot.h`、`aboot.def`。
- USB 驱动：`src-tauri/resources/drivers/`（MUSBSer INF + 安装器，参考工具原样提供）。
- 参考文档：`docs/AbootUG.pdf`（原始目录中）与解包文本 `D:\hardware_dev_app\aboot-tools-2021.04.06-win-x64\_analysis\AbootUG.txt`。
- 原理图解：`D:\hardware_dev_app\aboot-tools-2021.04.06-win-x64\aboot烧录原理图解.html`。

## 1. C API（aboot.dll 导出）

x64 Windows，cdecl 调用约定，全部为裸 C 符号：

```c
int  aboot_engine_init(void);
void aboot_engine_exit(void);
void aboot_engine_register_cb(aboot_callback_func_t cb, void *ctx);
void aboot_engine_unregister_cb(void);

int  aboot_download_init(const char *json);        // {"path": "C:\\fw\\pkg.zip"}
int  aboot_download_start(const char *json);       // 见 §3
void aboot_download_stop(void);
int  aboot_download_enable_device(const char *json); // {"path": "COM3"}
int  aboot_download_get_trainings(void);           // 触发 trainings 事件
int  aboot_download_config_trainings(const char *json); // 端口顺序 JSON 数组
```

回调签名：

```c
typedef void (*aboot_callback_func_t)(const char *json, void *ctx);
```

- 回调在引擎内部线程触发，**不能阻塞**。
- `json` 为 UTF-8、jsoncpp 风格的美化 JSON（多行、`" : "` 分隔）。
- 加载方式：`LoadLibraryW(path)` + `GetProcAddress`（无需导入库）。
- 调用顺序：`register_cb` → `engine_init()` →（`download_init` → `download_start` …）→ `download_stop` → `unregister_cb` → `engine_exit`。
- `engine_init()` 会启动 lwIP（网络协程），因此启动后可能立即收到两条 `event:0` 的 lwIP 日志，属正常现象。
- `download_init` / `download_start` / `enable_device` 立即返回 0 表示请求已受理，真正的结果通过回调事件异步返回。

探测结果：引擎初始化、包解析、下载启动/停止在本机（无烧录设备）均验证通过。

## 2. 回调事件

JSON 顶层固定包含 `"event"`（整数，枚举如下），其余字段按事件类型不同。

| event | 名称 | 事件负载 |
|---|---|---|
| 0 | SYSTEM_LOG | `{"event":0,"locationInfo":"","message":"15:44:45.721 Starting lwIP ...\n"}` |
| 1 | DOWNLOAD_INIT | `{"event":1,"commands":[...],"partitions":[...]}` |
| 2 | DOWNLOAD_START | `{"event":2}` |
| 3 | DOWNLOAD_STOP | `{"event":3}` |
| 4 | DOWNLOAD_GET_TRAININGS | `{"event":4,"trainings":[...]}` |
| 5 | DEVICE_NEW | `{"event":5,"path":"COM3","order":1,"status":"ONLINE","enabled":false,"locationInfo":"Port_#0003.Hub_#0006"}` |
| 6 | DEVICE_CHANGE | `{"event":6,"path":"COM3","order":1,"status":"RUNNING","enabled":true,"progress":123456,"locationInfo":"Port_#0003.Hub_#0006"}` |
| 7 | RELEASE_LIST_PRODUCTS | `{"event":7,"products":[...]}`（本项目不需要） |
| 8 | RELEASE_GENERATE | 同上（不需要） |
| 9/10 | PRODMODE_START/STOP | 生产模式（不需要） |
| 11/12 | RELEASE_KEYGEN/SIGN | 不需要 |

`DEVICE_CHANGE` 的 `status` 取值（参考实现中出现）：
`CONNECTING` / `ONLINE` / `RUNNING` / `SUCCEEDED` / `OFFLINE` / `FAILED...`（以 `FAILED` 开头的失败态）。
`progress` 为累计“进度权重”数值（不是百分比）。
单个设备烧录完成时发 `status: "SUCCEEDED"`；引擎日志会出现 `all finished. total time: xx.xxx s`。

`locationInfo` 是 USB 端口物理位置（多设备场景用于固定顺序，单设备可忽略）。

### DOWNLOAD_INIT 负载

`commands`（数组，元素字段视 command 而定）：

```jsonc
// require
{"command":"require","group":"0","name":"product","value":"arom|arom-tiny","image":null}
// call（把 img 送进内存并执行）
{"command":"call","group":"0","image":"preboot.img","imageSize":25776,"version-bootrom":null}
// partition（下发分区表/Flash 信息）
{"command":"partition","group":"0","image":"partition.bin","imageSize":2188}
// flash
{"command":"flash","group":"2","image":"cp.bin","imageSize":3231744,"partition":"cp","weight":6463488}
// erase
{"command":"erase","group":"4","partition":"nvm","productionOnly":true,"weight":1048576}
```

- `group` 为字符串；`"0"` = 强制执行、不可取消。
- `productionOnly:true` = 仅生产模式执行，开发模式 UI 中锁定不勾选。
- `weight` = 该步骤的进度权重；进度百分比 = `Σ(已执行步骤 weight) / Σ(选中步骤 weight)`，设备事件 `progress` 即累计权重。
- `imageSize` 为包内镜像字节数。

`partitions`（数组，字段：`depth,name,type,start,size,vstart,vsize`）：

```jsonc
{"depth":0,"name":"all","type":"group","start":0,"size":16777216,"vstart":4294967295,"vsize":16777216}
{"depth":1,"name":"external","type":"flash","start":0,"size":16777216,"vstart":2147483648,"vsize":16777216}
{"depth":2,"name":"bootloader","type":"ubi","start":0,"size":147456,"vstart":2147483648,"vsize":147456}
{"depth":2,"name":"system","type":"part","start":147456,"size":4431872,"vstart":2147631104,"vsize":4431872}
{"depth":3,"name":"ptable","type":"raw","start":147456,"size":4096,"vstart":2147631104,"vsize":2188}
```

- `size` 为分区容量（Flash 地址空间），`vsize` 为实际镜像大小；`start/vstart` 为对应起始地址。
- 分区树以 `depth` 表达父子层级；`all` → `external` → 各分区。

## 3. 启动参数（aboot_download_start）

参考 UI 实际传入（`aboot.h` 文档未列全，但引擎接受）：

```jsonc
{
  "baudRate": 115200,       // UART 波特率（USB 模式忽略）
  "usbOnly": true,          // 只监听 USB 下载口
  "usbAutoEnable": true,    // USB 设备出现后自动接管
  "enableOnce": false,      // 只允许启用一次
  "productionMode": false,  // 生产模式（全命令、无日志）
  "atFallback": false,      // 对已开机设备发 AT$MYDOWNLOAD=1 尝试重启进下载模式
  "reboot": false,          // 烧完自动重启设备
  "autoBoot": false,        // 烧完自动启动
  "dumpEnable": false,
  "disabledGroups": ["4","5","6","7"]  // 开发模式下不执行的 group（生产模式省略）
}
```

## 4. 参考 UI 行为（用于功能对齐）

- 主界面：Release package 选择框 + 开始按钮；选项：Production mode / Save log / Display log /
  USB device only / Auto enable for USB / AT Fallback / Action after finished（None/Reboot/Go）/ Baud rate。
- 选择 zip 后立即 `engine.init(path)`，收到 `init` 事件后显示「Download command table」与「Partition table」。
- 开发模式命令表可勾选，按 group 联动；group 0 与 productionOnly 行锁定；
  `Start` 时把未选中的 group 作为 `disabledGroups`。
- 点击 Start 后进入结果页，显示 COM 按钮（自动启用模式下自动 enable）、每设备状态与进度、Save Training Order。
- 日志由 `message` 事件渲染；默认自动滚动，最多保留最近 1000 行；可导出 `aboot.log`。
- `new` 事件：新设备抵达；`change` 事件：设备状态/进度更新；点击 COM 按钮 = `enable(path)`。
- 参考 UI 的进度条按设备显示；本项目额外显示全局进度（权重归一化）。

## 5. 进程隔离（重要实现决策）

**现象**：在 Tauri/WebView2 主进程内调用 `aboot_engine_init()` 后，DLL 内部工作线程会很快
触发 `STATUS_ACCESS_VIOLATION`（0xC0000005，间接跳转到非法地址）。相同代码在控制台进程、
WinForms（console / winexe 子系统）进程中均稳定运行。已用 procdump + minidump 验证崩溃线程
的调用栈均位于 `aboot.dll` 内，与 Tauri 侧代码无关。

**方案**：引擎运行在独立的宿主子进程中，主进程不加载 `aboot.dll`：

```
gb05-forge.exe（主进程，WebView2）
  └─ spawn: gb05-forge.exe --engine-host（无窗口子进程）
        └─ LoadLibraryW(aboot.dll) → engine_init → 回调
  主进程 ⇄ 子进程：stdin/stdout JSON Lines
```

协议：

- 宿主启动后输出 `{"type":"ready","ok":true,"dllPath":"..."}`（失败 `ok:false`）。
- 引擎事件：`{"type":"event","data":<回调原始 JSON>}`。
- 主进程请求：`{"id":<u64>,"cmd":"open_package","path":"..."}`。
- 宿主响应：`{"type":"response","id":<u64>,"ok":true,"data":...}` 或 `ok:false,error:"..."`。
- 命令集：`status` / `open_package` / `start_download(options)` / `stop_download` /
  `enable_device(path)` / `get_trainings` / `exit`。

实现文件：

- `src-tauri/src/engine.rs`：FFI 封装（仅宿主进程使用）。
- `src-tauri/src/engine_host.rs`：`--engine-host` 子进程主循环。
- `src-tauri/src/engine_client.rs`：主进程客户端（spawn、管道、请求/响应、事件转发）。
- `src-tauri/src/main.rs`：`--engine-host` 参数分发。
- `src-tauri/src/lib.rs`：Tauri setup 启动宿主、命令代理、退出清理。

UI 侧无需感知进程边界；`engine_status`、`open_package` 等命令与事件契约保持不变。
宿主进程名与主进程相同，任务管理器中可见两个 `gb05-forge.exe`（其中一个无窗口）。

**诊断开关**：`GB05_DISABLE_ENGINE=1` 跳过引擎启动（排查 UI 层问题时使用）。

## 6. 测试物料与自测

- 已用 `arelease.exe` 从参考 `config/` + 构造的 `images/` 生成测试包：
  `.probe/test_pkg.zip`（CRANE 16MB，30 条命令 / 27 个分区，可被引擎正常解析）。
- 自测：
  ```powershell
  cd src-tauri
  $env:ABOOT_DLL="D:\hardware_dev_app\gb05-forge\src-tauri\resources\aboot.dll"
  $env:ABOOT_PKG="D:\hardware_dev_app\gb05-forge\.probe\test_pkg.zip"
  cargo test --test engine_selftest -- --ignored --nocapture
  cargo test --test engine_host_selftest -- --ignored --nocapture --test-threads=1
  ```
- 参考应用内嵌 UI 已解包到 `.probe/refapp/`（`main.bundle.js` 可检索事件处理逻辑）。
  该目录仅用于分析，不提交、不打包。

## 7. 资源与打包

- `src-tauri/resources/aboot.dll` → 应用运行目录旁（dev）或 resources（bundle）。
- `src-tauri/resources/drivers/` → 驱动安装入口（UI「安装驱动」按钮打开 `DrvInstaller_x64.exe`）。
- 运行时按以下顺序查找 DLL：
  1. 环境变量 `GB05_ABOOT_DLL`
  2. 可执行文件同目录 `aboot.dll`
  3. `resources/aboot.dll`（安装目录 / Tauri resource dir）
  4. `CARGO_MANIFEST_DIR/resources/aboot.dll`（开发）
  5. `D:\hardware_dev_app\aboot-tools-2021.04.06-win-x64\aboot.dll`（本机参考工具兜底）
- 浏览器模式（无 Tauri）使用前端 mock 模拟引擎，便于 UI 开发/演示；截图与浏览器预览均为模拟数据。
