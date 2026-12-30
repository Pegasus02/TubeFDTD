# 配置远程计算

使用系统 OpenSSH 的公钥认证和 Slurm。程序未内置可用站点。没有配置时，本机计算仍可使用。

1. 将 [模板](cluster-test.example.json) 复制为 `cluster-test.json`，保存在本机的配置目录。Windows 默认使用 `%LOCALAPPDATA%/TubeFDTD/profiles/`，macOS 默认使用 `~/Library/Application Support/TubeFDTD/profiles/`。也可用环境变量 `TUBEFDTD_PROFILES` 指定绝对目录。其他配置名须与工作台选择的名称一致。
2. 填写 `host`、`port`、`user`。向管理员独立核对主机公钥的 SHA256 指纹，将包含 `SHA256:` 前缀的完整指纹填入 `fingerprint`。缺少指纹或不匹配时连接会失败。若无法扫描到候选公钥，可将管理员提供且已核验的条目加入本机 OpenSSH 的 `known_hosts`。私钥由系统 SSH 管理，请勿把私钥、密码或真实配置提交到仓库。
3. 核实分区、账户、设备型号、CUDA 模块和 CPU 作业预留 GPU 的规则。`gpu-example` 仅为占位名。`workdir` 和示例中的 `python` 都相对远端用户主目录。独立后端使用 `~/TubeFDTD_Workbench_03/bin/tubectl`，需要按[后端说明](../backend/README.md)先部署并配置实际的调度策略。
4. 先检查连接和配对信息，再查看资源与预检结果。客户端直连并强制校验主机密钥。权限、配额、零计费条件或空闲资源无法确认时停止提交，不自动切换分区或引擎。
