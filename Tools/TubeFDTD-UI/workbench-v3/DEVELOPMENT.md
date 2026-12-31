# 工作台开发导览

普通工程和固定四卡预设共用工作台，各自维护请求、任务选择和结果。先按[构建说明](README.md)准备开发环境。除特别说明外，路径和命令都相对于本目录。

## 从入口定位实现

| 要修改的行为 | 先看这里 | 要一起核对的边界 |
|---|---|---|
| 普通计算和监视器 | [Python 内核](../../../src/tube_fdtd/) 与 [内核测试](../../../tests/) | 保留 CPU、单卡和 `Solver(cuda_block=…)` 接口。变更执行文件时核对 [内核清单](local/rc1.json) 与 [适配器清单](local/adapter.json) 的来源和摘要 |
| 导入、建模和预检 | [studio](studio/src/)、[app](app/src/)、[local](local/) 与 [spec](spec/) | UI 编辑草稿，宿主路由请求，转换器冻结输入，worker 执行预检和求解。编辑或切换目标后重新预检 |
| 普通远端的设备和精度 | [capabilities.rs](studio/src/backend/capabilities.rs)、[verify.rs](remote/src/verify.rs)、[bundle.py](backend/bundle.py) | 界面按目标预检工程，上传前复核冻结文件，服务端独立验证输入。单卡只支持 FP32。Windows CPU 不占卡，Slurm 预留规则由站点确认 |
| 普通远端的任务生命周期 | [backend.rs](studio/src/backend.rs)、[远端客户端](remote/src/backend.rs)、[服务端](backend/service.py) | 同一请求 UUID 只受理一次。切换页面后，迟到的收取回执可写入历史。取消须重新核实归属、修订、作业号和时间 |
| 调度和发行 | [后端说明](backend/README.md)、[发行清单](backend/release_files.py)、[Windows 服务](backend/windows/README.md) | 两端共享任务记录和校验。各自装入平台锁、文件操作和调度实现。服务端使用 `tubectl` 管理，桌面断开不终止任务 |
| 固定四卡预设 | [面板](studio/src/backend/large.rs)、[进程调用](studio/src/backend/large/client.rs)、[专用协议](large/preset_protocol.py)、[管理器](large/manager.py) | 不接受工程、草稿或脚本。命令行参数只允许五个动作，只有取消带十进制作业号。计算代码由站点单独核准 |
| 普通结果和导出 | [收取](remote/src/backend/receive.rs)、[加载](studio/src/results/files.rs)、[切片](studio/src/results/sampling.rs)、[发布](studio/src/results/publish.rs) | 核验回执和数组后绘图。默认切片与详细导出共用取样，通量表头各自固定。使用新目录，完成后写元数据。固定预设的摘要 ZIP 单独保存 |

## 安装与兼容

- `python -I -B prepare.py --stage` 从本仓内核准备运行副本，校验普通执行包。安装 Windows 四卡入口时追加 `--large`，同步更新 [控制器](large/control.py) 和协议文件。两项都用相同源码编译到桌面程序作内容比对。若文件已被修改，在新目录构建，保留原安装和运行数据。
- 用户站点保存在 `TUBEFDTD_PROFILES` 指定的绝对目录，默认路径见 [SSH 设置](remote/README.md)。普通 v1 使用本机配对。固定预设使用 [large.json 示例](large/large.example.json) 引用站点，额外绑定主机公钥、管理器路径和批准的版本摘要。新管理器还核实任务标签。旧管理器只保留查询、日志、收取和经核对的取消。
- 普通远端每项 1–100000 步和 1–64 个监视面。结果数组小于 31 MiB，连同清单至多 32 MiB，含日志和辅助文件的收取总额至多 44 MiB。普通 SSH 标准输出至多 4 MiB。本机读取的数组预算为 128 MiB。[四卡摘要](large/README.md)另有 8 MiB 的原文件预算，允许日志截尾和缺项。它不进入普通历史结果列表。
- [清单预检](manifest.rs) 由桌面和上传端共用，服务端在 [bundle.py](backend/bundle.py) 独立检查。两端按紧凑 UTF-8 JSON 计算下界。头部计入输入、介电常数数组、worker、适配器、两份体场和内核文件的摘要。每个面的 ID 出现在 E、H 两个文件名、采样描述和通量键中，共四次。两份数组描述各含一个摘要，频率和通量列表各有一对方括号，合计有两倍于频点数减一的逗号。每项浮点通量至少 3 字节。
- 下界超过 1 MiB 时拒绝新任务。桌面另按每项通量 24 字节、运行元数据预留 4 KiB 估算风险，这部分只用于分批提醒。实际通量、设备和版本等元数据仍由冻结 worker 在导出时按完整清单检查。预检无法保证临界输入导出成功。历史读取不使用新投递规则。
- 旧平面波历史仍通过 [runner](../crates/runner/) 重开，保留 [旧契约](../contracts/v1/) 和 [桥接代码](../bridge/)。旧 B08 回读、`remote/node.py` 和 `remote/gateway.py` 保持原路径。`backend/node.py` 随独立服务发行，拥有单独的调度归属和退出记录。正式诊断入口为 `tube-backend-check`。旧通道的探测可能申请作业，离线测试不调用它。
- [示例目录](Examples/) 中的模型、缓存和夹具按原字节保留。变更示例前检查引用与摘要。主机资料、真实配对、运行账本、预设执行包和科研数据保留在各自的部署或数据目录。

### 普通远端提交与回执

普通远端新任务检查准备包的 `assets_sha256` 和监视面 ID。界面使用已核对摘要的资产表，客户端在持久化新意图及预留上传目录前复查。仅在资产表中出现的 CAD 网格节点会触发资产名称检查。保留名 `fixture_only` 按大小写精确匹配。本机准备、历史读取和旧请求对账仍可使用原输入。

提交新任务前，界面检查目标、步数、监视面、结果数组预算和激励。单卡 CUDA 要求 X 轴最多 131070 格，Y 轴最多 262140 格。CPU 不受这两项限制。软点源幅度 `amplitude_v_m` 和电偶极矩 `moment_cm` 须为有限非零数。CPU 和 GPU 的 FP32 要求绝对值在 `f32::MIN_POSITIVE` 到 `f32::MAX` 之间，含两端。CPU FP64 保留有限非零的双精度数，不套用 FP32 范围。预检通过后仍须核验文件摘要和实际执行资源。

新请求首次写入 `intent.json` 前，客户端若在复制或校验输入时失败，会返回 `LOCAL_INPUT/` 标记。界面保留连接并提示检查本机工程。如果正在跟随其他作业，下一次自动刷新从本次提示起再等 5 秒，避免过期的轮询立即清除错误。已有待核实请求、意图写入后的失败或丢失回执均需按原请求 UUID 对账。单凭 `BAD_GRID`、`BUDGET` 或 `HASH` 无法认定请求未发送，勿另建任务重试。

当新版预检拒绝旧意图的原始输入时，客户端只查询原站点列表。唯一匹配并核验成功后，返回与正常提交相同的 `ok`、`v`、`owner`、`backend_id` 和 `task`。其他列表记录和分页字段不会写入响应，本机回执仍只保存任务。查询失败或身份、摘要、原始任务归属冲突时，保留待核实状态。

### 在桌面查看旧平面波历史

启动正式工作台前，将 `TUBEFDTD_LEGACY_HISTORY` 设为已有的绝对父目录。例如在 PowerShell 中设置 `$env:TUBEFDTD_LEGACY_HISTORY = 'D:\Archive\PlaneWave'`，其中每个任务的结果存为 `<任务编号>/result.json`。工作台只列出协议为 1 且编号与子目录匹配的条目，打开时由 runner 复核。无效目录会被忽略。测试使用的 `TUBEFDTD_LEGACY_RESULT` 指向单个结果文件。普通本机三维任务重开仍需完整的工程快照、退出凭据及验证文件。

### 本机事件日志

宿主独占写入 `worker.jsonl`，Windows 写入期间允许其他进程读取。退出凭据记录流入的字节数、SHA-256 和刷盘后读回的 `after_sync`。关闭日志后，在验证和重开时再次比较日志与凭据。历史凭据仍按原有流摘要核验。遇到 `HASH` 请保留整个任务目录并检查各阶段的长度和摘要，另用新目录复测。不要用显示事件回填原始日志。

## 修改后检查

1. 在干净目录按[工作台回归检查](README.md)运行测试。只需检查可选特性的编译时，可用 `cargo test --workspace --locked --release --all-features --no-run`。发布用默认特性构建，保留 `Cargo.lock`。本机可用依赖缓存时可追加 `--offline`。
2. 在 Windows 上交叉验证结果时，将 `TUBE_WINDOWS_FIXTURE` 指向尚不存在的绝对目录，再运行 `backend/windows/test_winqueue.py`。将 `TUBE_RESULTS_TEST` 指向该目录，执行以下两条命令。检查完成后清除临时环境变量，避免复用旧输出。

   ```sh
   cargo test --locked --release -p tube_remote verified_windows_fetch -- --ignored
   cargo test --locked --release -p tube_studio roundtrip_local_and_fetched -- --ignored
   ```

3. `large/test_large.py` 使用模拟调度器验证单节点选取、重复请求、取消和摘要。完整的四卡执行依赖站点提供的冻结内核、作业脚本和设备环境。离线归档核验只检查字节与清单。跨卡一致性、真实光学工程、macOS 签名和启动都需要对应的独立验证。
4. `backend/test_package.py` 同时核对两个节点入口共有的七段执行逻辑。各入口仍独立打包。改动核心、PML、光学转换或 worker 的延迟导入时，分别检查内核测试、输入转换、独立 worker 与两个发行包，避免在登录端加载求解依赖。
