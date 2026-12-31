# Windows 独立单槽队列

工作站用一个执行槽按提交时间运行普通工程。CPU 任务不预约 GPU，GPU 任务只使用逻辑卡 0 的 FP32。工作站持有任务，断开客户端或关闭工作台不会触发取消。v1 回执保留 `slurm` 状态字段，实际调度器为 `windows-local`，作业号为 `win-…`。大规模预设使用独立的管理器。

## 离线构建和测试

在工作台根目录执行。计算环境需要 64 位 Python 3.10 或更高版本，以及 NumPy 1.24 至 3.0 之前的版本。建议使用 Python 3.11 和 NumPy 1.26.4。GPU 计算还需要兼容的驱动和 [CUDA 依赖](../../requirements-win64.txt)。

```powershell
python -I -B -X utf8 prepare.py --stage
python -I -B -X utf8 backend/windows/package.py dist-backend
python -I -B -X utf8 backend/windows/test_winqueue.py
```

SSH 服务和实例初始化另外需要 [AsyncSSH](requirements.txt)。在服务端的独立 Python 环境中执行 `python -m pip install -r backend/windows/requirements.txt`。普通工作台和离线打包无需安装此依赖。缺少该依赖时，测试会跳过端点检查。

打包器校验执行清单、生成 `home03-<摘要>.zip` 并打印 SHA-256。它直接使用与 [Slurm 包](../README.md) 相同的服务、存储入口、输入校验、CLI 和执行文件。Windows 包中的 `scheduler.py` 调用 `winqueue.py`。测试在临时目录解开同一格式的包，用合成输入运行小型 CPU 测试和排队取消，既不监听端口也不连接工作站。

若要联测 Rust 回传校验、结果读取和导出，可将 `TUBE_WINDOWS_FIXTURE` 指向现有父目录下全新的绝对路径，再运行上述 Windows 测试。成功后执行 `cargo test --locked --release -p tube_remote verified_windows_fetch -- --ignored` 核对收取清单与数据。再将 `TUBE_RESULTS_TEST` 设为同一路径，执行 `cargo test --locked --release -p tube_studio roundtrip_local_and_fetched -- --ignored`。目录含本机设备与任务元数据，限本机测试，请勿提交。默认不保留夹具。

## 配置新实例

1. 在 Windows 工作站选择当前账户专用的 NTFS 目录。核对 ZIP 来源和摘要，解压到此目录下的 `releases`，保留 `home03-<摘要>` 子目录。初始化时会在与 `releases` 同级的 `TubeFDTD_Workbench_03` 中建立实例、私钥和任务目录。不要把这些文件放入源码库或覆盖已有实例。
2. 在解压后的版本子目录中使用装有 AsyncSSH 的 Python。将桌面端用于登录的公钥保存在本机，示例命令仅绑定回环地址，端口 2222 为示例值。跨机使用须指定实际接口，并通过防火墙限制客户端来源。服务端拒绝通配地址。

```powershell
python -I -B -X utf8 initialize.py --bind 127.0.0.1 --port 2222 --pub client.pub
python -I -B -X utf8 tubectl.py hello
python -I -B -X utf8 tubectl.py doctor
python -I -B -X utf8 endpoint.py
```

3. 服务程序在前台运行。可在工作站另一个终端中用同一版本的 `tubectl.py` 管理任务。若计算环境与服务 Python 分开，在启动服务及 CLI 前将 `TUBEFDTD_HOME_PYTHON` 设为计算环境的 Python 绝对路径。
4. 在桌面端按[配置目录说明](../../remote/README.md)保存 [Windows 模板](windows.example.json) 的副本，例如 `workstation.json`。按实际接口填写 `host` 和 `port`，用初始化输出中的 `owner` 填写 `user`，独立核对 `fingerprint` 和实例 UUID。工作台选用对应配置名并发起配对。工作站通过 `tubectl.py clients` 核实请求，再用 `tubectl.py approve 客户端UUID` 授权。仅公钥认证，服务只开放固定 RPC 和临时授予的文件传输。
5. 运行中可用 `tubectl.py list` 和 `tubectl.py status 任务UUID` 查询。网络中断后先查原任务，重发同一逻辑请求时沿用原请求 UUID。仅显式取消会写入取消请求，参数取自最新状态，见 `tubectl.py cancel --help`。

完成后，工作站保留 `result.local.json` 和 `worker.local.jsonl` 原件。用于回传的 `result.json` 记录调度器和两份原件的摘要。接收端校验文件与任务归属，物理验收仍需独立进行。

## 队列异常与恢复

Windows 发布任务目录时若短暂遇到访问拒绝，会在目录锁内每隔 20 毫秒重试原子改名，最多尝试 20 次。已有任务目录会被保留。整个过程发生在调用调度器之前，同一任务只提交一次。

运行 `python -I -B -X utf8 tubectl.py doctor` 查看 `capabilities`。其中 `damaged` 列出异常任务 UUID，`blocked` 列出需要先核对才能继续派发的任务，属于前者的子集。每项最多显示 32 个 UUID，总数分别在 `damaged_count` 和 `blocked_count`。

队列扫描时会对照 `exit.json` 核实已结束任务的身份、时间和退出状态，无须逐次读取场数组。只有启动前失败的记录可以没有退出凭据。已启动的任务即使在 `winqueue.json` 中标为结束，凭据缺失或冲突时仍须核查。

当 `winqueue.json` 损坏时，调度器会保留原件。监督进程释放锁、任务账本和独立退出凭据能证明已结束时，队列可以跳过该记录。若写入 `exit.json` 后更新队列终态时中断，下次查询或扫描会尝试恢复。恢复或跳过已完成的记录前，还须通过事件序列、结果清单、数组、输入和本机原件的摘要核验。

若仍可能占槽或凭据不全，工作站报告 `QUEUE_REVIEW` 并暂停派发。等待中的请求保留原 UUID，仍可显式取消。用 `tubectl.py status 任务UUID` 和 `tubectl.py events 任务UUID` 核对相关任务，并在工作站确认监督进程与计算进程是否仍在运行。保留原始文件和锁，恢复可核验的记录后再刷新。队列不会自动重新运行中断的求解。

## 求解退出与日志写入

`exit.json` 中的 `preflight_exit` 和 `launch_exit` 分别记录预检与求解进程的退出码。`code` 还反映监督进程能否写出完整结果。监督进程核对每条事件的写入字节数，刷盘并关闭 `worker.local.jsonl` 和 `worker.jsonl`，回读比对摘要。两份事件日志通过检查且 `stderr.log` 正常关闭后，才可写入 `exported` 成功凭据。

即使求解退出码为 0，日志写入不足、关闭出错或回读摘要不符也会导致导出失败。确认子进程均已退出后，队列记录 `FAILED`，拒绝收取该结果并允许后续任务占槽。若无法确认子进程退出，任务保持未结束，按上面的 `QUEUE_REVIEW` 流程核对。
