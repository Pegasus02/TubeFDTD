# 配置远程计算

普通工程通过系统 OpenSSH 使用公钥认证，可接入 Slurm 或 [Windows 单槽队列](../backend/windows/README.md)。后者请使用 [Windows 模板](../backend/windows/windows.example.json) 和对应服务端安装说明。下方步骤以 Slurm 为例。程序未内置可用站点。没有配置时，本机计算仍可使用。

1. 将 [模板](cluster-test.example.json) 复制为 `cluster-test.json`，保存在本机的配置目录。Windows 默认使用 `%LOCALAPPDATA%/TubeFDTD/profiles/`，macOS 默认使用 `~/Library/Application Support/TubeFDTD/profiles/`。也可用环境变量 `TUBEFDTD_PROFILES` 指定绝对目录。其他配置名须与工作台选择的名称一致。
2. 填写 `host`、`port`、`user`。向管理员独立核对主机公钥的 SHA256 指纹，将包含 `SHA256:` 前缀的完整指纹填入 `fingerprint`。缺少指纹或不匹配时连接会失败。若无法扫描到候选公钥，可将管理员提供且已核验的条目加入本机 OpenSSH 的 `known_hosts`。私钥由系统 SSH 管理，请勿把私钥、密码或真实配置提交到仓库。
3. 核实分区、账户、设备型号、CUDA 模块和 CPU 作业预留 GPU 的规则。`gpu-example` 仅为占位名。`workdir` 和示例中的 `python` 都相对远端用户主目录。独立后端使用 `~/TubeFDTD_Workbench_03/bin/tubectl`，需要按[后端说明](../backend/README.md)先部署并配置实际的调度策略。
4. 先检查连接和配对信息，再查看资源与预检结果。客户端直连并强制校验主机密钥。权限、配额、零计费条件或空闲资源无法确认时停止提交，不自动切换分区或引擎。

正式 v1 诊断入口为 `tube-backend-check ROOT PROFILE OP`，标准输入接受单个 JSON 对象。`tube-remote-check` 属于旧通道，其探测可能申请作业，不能用于普通离线自检。[固定预设控制器](../large/README.md)有单独的配置与身份核验，不使用普通后端配对令牌。

桌面刷新普通任务时逐页核对实例、账户、任务和游标，读完再按受理时间倒序更新。若中途断开，重新连接会从第一页开始。旧后端的完整单页仍可读取。旧端响应超限或自动读取超过 64 页时，已核验连接保留，可在“账户任务”中输入完整任务 UUID，点击“按编号查询”。列表中的旧状态需重新核实。身份核对失败仍会断开。

诊断工具的 `list` 接受 `{}` 自动读取，或 `{"page_size":256}` 只读一页。分页需支持该功能的后端，续页用 `{"page_size":256,"after":"上一页的 next 值"}`，直到 `next` 为 `null`。单查用 `status` 和 `{"task_id":"完整任务 UUID"}`。详见[分页说明](../backend/README.md#历史较多时分页)。
