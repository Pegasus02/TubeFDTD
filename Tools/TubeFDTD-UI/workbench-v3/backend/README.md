# TubeFDTD 独立 Slurm 后端

本目录提供协议 v1 的命令行和 SSH 入口。Slurm 托管已受理的作业，关闭桌面窗口或 SSH 连接后作业继续运行。桌面和命令行共享远端任务记录。

## 站点准备

- Linux 登录节点和计算节点须共享用户主目录。登录端使用 `/usr/bin/python3`，计算端和光学输入检查使用 `$HOME/.venvs/tubefdtd/bin/python`，建议 Python 3.11 和 NumPy 1.26。GPU 还需兼容驱动、CuPy 和 CUDA。核对 `scheduler.py` 的 Lmod 初始化和 `cuda/12.8` 模块。
- 打包前将 `scheduler.py` 中的示例分区 `gpu-example` 替换为已核实的预付费分区。后端固定使用 `p100-16g` 和 `normal` QoS。分区须禁用抢占，CPU、内存和 GPU 的 Slurm 计费权重须明确为零，且仅能匹配一项有效配额。缺失或冲突时拒绝提交。部署者还应向站点核对额外收费规则。
- 每项作业申请 1 个 CPU 核、2048 MiB 内存、1 张 P100，限时 300 秒。总额度取有效配额与 4 张卡的较小值，排队预约也占用额度。**CPU 模式仍占用一张卡**，计算时禁用 CUDA。CPU 支持 FP32 和 FP64，GPU 支持 FP32。

## 构建和安装

先在工作台根目录校验内核并准备执行包。以下是使用新输出目录的示例。

```sh
python prepare.py --stage
mkdir dist-backend
python backend/package.py dist-backend
```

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
