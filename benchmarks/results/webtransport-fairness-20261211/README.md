# WebTransport 发送公平性实测 · 2026-12-11

报告见 [WEBTRANSPORT-FAIRNESS.md](../../../docs/WEBTRANSPORT-FAIRNESS.md)。本轮只修改 WT 写入粒度和竞争时的协作调度，未启用 macOS 私有批量 API。

- `accepted-normal-*`：最终候选 `active16` 与基线交错运行，各 3 次、每个负载 5 秒；包括空载、下载、双向、mixed32 和慢读者。
- `accepted-128-*`、`accepted-wan200-*`、`accepted-reverse-*`：分别为 128 路、模拟 200 ms RTT / 100 Mbps、反向转发；每项每版本仅一次。
- `accepted-verification-commands.json`：完整命令、退出码、实际耗时、可执行文件 SHA-256；路径保留真实运行位置。
- `diagnostic*`：短写从 Pending 到完成的临时诊断。临时日志和诊断字段未保留到生产代码。
- `cap16`、`yield16`、`yield64`、`normal-final-*`：分离变量和取舍实验。名字中的 final 不代表最终采纳。
- `udp-large-recheck-*`：大报文 UDP 三轮交错复测，保留首轮异常和所有逐次结果；原生小报文只做一次补测。
- `final-smoke.csv`：清理临时诊断与空写错误处理后，实际最终二进制的 mixed32 复测。
- `implementation.patch`：相对基线的生产代码与回归测试差异。
- `validation-*`：功能回归、静态检查和构建记录；在性能测试结束后运行。

每次 CSV 的 P95 只覆盖串行回显已发出的请求；汇总使用每次指标的中位数，不是合并请求的百分位。吞吐分母包含排空时间，RSS 是两个隧道进程结束负载后的快照；本机结果不代表生产、WAN 或其他平台保证。源代码快照用于解释试验，实际实现以仓库 src/webtransport.rs 为准。
