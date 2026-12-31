# TubeFDTD 独立后端 v1

本目录提供协议 v1 的命令行和 SSH 入口。Slurm 托管已受理的作业，关闭桌面窗口或 SSH 连接后作业继续运行。桌面和命令行共享远端任务记录。

Windows 后端与 Slurm 共享普通 v1 任务协议和执行清单，安装与运行条件见 [Windows 单槽队列](windows/README.md)。下述配额和调度规则仅用于 Slurm。[大规模求解](../large/README.md)使用独立管理器，可复用本服务的资源查询。`four_gpu_candidates` 从全部候选节点中筛选，普通接口仍只显示前八台。

## 模块与兼容性

- `release_files.py` 以源码中的 `local/adapter.json` 复核暂存清单。两种发行包均含 15 个执行文件和同一份适配器清单。打包时不导入调度器、求解器或站点配置。
- `service.py` 处理请求、幂等、任务状态和取消。调度器统一提供 `capabilities`、`prepare`、`submit`、`inspect_job` 和 `cancel`。Slurm 包附带 `node.py`，Windows 包通过 `windows/scheduler.py` 接入 `winqueue.py`。
- `storage.py` 共用实例身份、审计、任务事件和写入流程。发行包只包含对应平台的文件权限、锁和原子发布实现，即 `posix_storage.py` 或 `windows_storage.py`。升级请安装整个发行包，旧版本可按原清单重新激活。
- `bundle.py` 独立复核输入及收取清单。普通远端每个任务允许 1–100000 步、1–64 个监视面，提交前校验输出数组合计小于 31 MiB。单卡 GPU 的 X、Y 方向分别最多 131070、262140 格。超限的目录包在创建任务前返回 `BUDGET`。CPU 不受这两项 CUDA 限制。收取时，结果清单与数组共用 32 MiB，含日志等辅助文件的总额为 44 MiB。物理验收单独进行。
- `result.json` 自身最多 1 MiB。提交前合计各面名称、采样描述、频谱数组信息、频率、通量列表及必要摘要的最少字节数。下界已超限时返回 `BUDGET`，请分批计算频点。清单的实际大小还取决于通量数值和运行环境，最终以导出时的字节检查为准。
- 普通远端保留精确小写的 `fixture_only` 作为演示数据标记。CAD 网格节点的 ID 会成为输入包 `assets_sha256` 的键，监视面 ID 会成为结果 `flux_w_s2` 的键。两者若与该标记冲突，新版工作台在提交前提示改名。请在源模型改名并重新准备目录包。服务端仍拒绝带演示标记的输入和结果。
- 升级前已发出的请求若丢失回执，仍可在桌面使用“原请求重试”。当本地快照完整但新版预检拒绝提交时，桌面只查询原站点任务列表。请求编号唯一，且所属用户、后端、输入摘要、介电常数摘要、引擎和精度均与原请求相符时才补回执。未匹配时保留待核实状态，不上传或新建作业。
- 普通 Slurm 作业在队列显示 `COMPLETED` 后可能仍等待记账。工作台优先采用服务端的布尔字段 `terminal`。明确为假时，已跟随的任务继续刷新。旧记录缺少该字段时才按调度状态判断。收取还要求完成状态与结果核验同时成立。

## Slurm 站点准备

- Linux 登录节点和计算节点须共享用户主目录。登录端使用 `/usr/bin/python3`，计算端和光学输入检查使用 `$HOME/.venvs/tubefdtd/bin/python`，建议 Python 3.11 和 NumPy 1.26。GPU 还需兼容驱动、CuPy 和 CUDA。核对 `scheduler.py` 的 Lmod 初始化和 `cuda/12.8` 模块。
- 打包前将 `scheduler.py` 中的示例分区 `gpu-example` 替换为已核实的预付费分区。后端固定使用 `p100-16g` 和 `normal` QoS。分区须禁用抢占，CPU、内存和 GPU 的 Slurm 计费权重须明确为零，且仅能匹配一项有效配额。缺失或冲突时拒绝提交。部署者还应向站点核对额外收费规则。
- 每项作业申请 1 个 CPU 核、2048 MiB 内存、1 张 P100，限时 300 秒。总额度取有效配额与 4 张卡的较小值，排队预约也占用额度。**CPU 模式仍占用一张卡**，计算时禁用 CUDA。CPU 支持 FP32 和 FP64，GPU 支持 FP32。

## Slurm 构建和安装

先在工作台根目录校验内核并准备执行包。以下是使用新输出目录的示例。

```sh
python -I -B prepare.py --stage
python -B -m unittest discover -s backend -v
python -I -B backend/package.py dist-backend
```

离线测试对比两个平台的普通执行文件，复核归档摘要、可重复构建和调度候选筛选。POSIX 环境还会从生成的 Slurm 包运行 `tubectl.py --help`。测试不提交作业。发现清单不匹配时，应核实源码与暂存输入，保留原文件，不手改摘要。

将生成的 tar.gz 传到目标账户的私有目录，核对 SHA-256 后解压。在解压出的版本目录执行以下命令。

```sh
umask 077
/usr/bin/python3 -I -B install.py
ctl="$HOME/TubeFDTD_Workbench_03/bin/tubectl"
"$ctl" doctor
"$ctl" hello
"$ctl" capabilities
```

安装目录固定为 `~/TubeFDTD_Workbench_03`。安装时校验清单并切换活动版本。可用 `install.py --list` 查看版本，或用 `install.py --activate 版本号` 回退。

## 配对和接管

在桌面端配置自己的 SSH 站点，先核实主机指纹。按 Ctrl+4 核验身份，对照独立终端的 `hello` 返回值确认账户、实例和协议，再发起配对。在终端执行 `"$ctl" clients`，核对本机客户端 UUID 后执行 `"$ctl" approve 客户端UUID`，返回桌面连接。撤权用 `deny 客户端UUID`。不同设备分别配对，不复制配对目录或私钥。

```sh
"$ctl" list
"$ctl" status "$task"
"$ctl" events "$task" --follow
```

将 `task` 设为列表中的任务 UUID。可用 `check 工程文件` 检查输入，`submit --help` 查看提交选项。每个新请求使用独立 UUID，丢失回执时先查询原请求，避免重复提交。显式取消前用最新 `status` 核实任务、修订号、作业号及提交和启动时间，参数见 `cancel --help`。

### 取消未收到成功回执时

先用 `status` 核对原任务。Slurm 未能启动 `scancel` 或 Windows 确认未发布 `cancel.request` 时，服务记录 `cancel_not_sent`，返回 `CANCEL_NOT_SENT`。若写入取消意图或更新游标时出错，服务在调用调度器前重读事件链，核实记录后标记未发出。确认调度状态仍为排队或运行中、`live=true`、`evidence=confirmed` 且 `control=none` 后，可用新的修订号和时间信息手动重试。排队转为运行时必须重新确认。

命令启动后超时、异常退出或无法确认取消文件是否已发布时，`control=cancel_pending`。已接收的请求标为 `cancel_requested`。两者都禁止再次发送。此时即使仍显示运行中，也请先核对调度记录和任务事件，以最终状态为准。

### 历史较多时分页

旧式 `list` 在可容纳时仍返回完整列表。收到 `LIST_LIMIT` 后改用分页，或直接用 `status "$task"` 查询已知任务。下列示例的 `cursor` 取上一页返回的 `next` 字符串。值为 `null` 表示读完。

```sh
"$ctl" list --page-size 256
"$ctl" list --page-size 256 --after "$cursor"
```

每页最多 512 条，含 `damaged` 中的损坏记录。响应按实际编码字节提前分段，保留 1 MiB 的 JSON 解码限制和 4 MiB 的 SSH 输出限制。按固定的任务目录名顺序续读，每页内按受理时间倒序显示。游标只用于排序比较。翻页期间新建的任务可能排在游标之前，刷新全部列表或按 UUID 单查即可。断开连接不会影响远端作业。

单条历史记录无法解析时，服务将其 UUID 列入 `damaged`，同页其他任务仍可查询。请保留原始记录，按 UUID 核对任务与退出凭据。列表缺项不能证明任务已经退出。Windows 单槽是否暂停派发可查看 [队列异常与恢复](windows/README.md#队列异常与恢复)。
