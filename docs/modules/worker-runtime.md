# 公共 worker 运行设施

```text
worker IPC → FrameReader（保留半帧进度）→ contracts wire 准入
                      │
           Session：Hello → Discover → Analyze → Ack / Reuse
                      │
   Java / Rust / Python / JS·TS / Go 引擎 → graph-io Encoder → IPC
                      │
   daemon Receiver：身份 / 阶段 / 序号 → graph-io Verifier
                      │
               核实摘要与行数 → VerifiedEnd → 候选
```

| 模块 | 职责 |
|---|---|
| ipc | 帧读写、帧长度检查、半帧恢复、取消后的有界 drain。帧布局与预解码规则在 contracts |
| session | 五个后端共用请求状态机，核对 attempt、合法阶段、一次 Replan、发布确认及复用策略 |
| declarations | Hello 后直接接收 ExtractDeclarations，逐文件交付 DeclarationResult。使用同一监督器、进程配额、取消和期限，跳过 Discover、Analyze、图交付及 Ack |
| analysis | 公共取消帧、期限换算和错误映射 |
| delivery | daemon 接收状态机，核对冻结 manifest/profile/baseline/producer，拒绝乱序和重复终态 |
| ffi | 有界专用 owner 线程及完成通知 |

声明提取按后端和解析版本分批。Rust、Python 在 worker 内直接解析，Go、TS 通过共享库同步借用缓冲区。Java 经现有 C ABI 会话和目标 JDK 的编译桥解析。每份源码的语法错误独立回报。最后一份结果后由会话策略转入 Closed 或 Idle，当前主机回收该次对比的进程与临时目录。

FreshProcess 完成后拒绝新任务；Reuse 回执后仍等待 daemon 的关闭控制帧。HealthyReuse 只在确认完成后重新接受 Hello。Java isolate 是否健康、G1 一进程一次创建和故障换进程由 Java worker/application supervisor 决定。

owner 队列最多 8 项，创建/调用/销毁可持有非 Send 引擎状态且始终位于同一 OS 线程；stop 不等待队列容量。完成通知要求一个值为 1 的字节，EOF/错误 token 拒绝，具体终态仍由后端验证。owner 超时不证明原生任务已停止，进程监督与输入释放由 application 负责。

Java 的 EngineRequest、结果描述符和 JSON 解码位于 java-worker。worker-runtime 依赖公共协议和模型。

application/supervisor 持有真实 child 与输入租约；回收线程独立于任务 runtime，未确认停止保留输入。worker-runtime 继续只管协议/FFI 机制，不拥有进程或 scratch。

Receiver 的 RequestBinding 包含单元 Scope；Begin 校验 replacement，Chunk 在交给临时候选前逐行校验范围。任一范围错误进入 Failed，忽略错误后继续发送正确 Chunk/End 也不能恢复成功。范围不替代候选的列形状、引用、coverage 或发布 CAS 校验。

Receiver 用本单元冻结输入校验行范围。原始行先参与 worker SHA 校验，填入唯一隐式 world 后再计算候选流 SHA。候选所收的行与 VerifiedEnd 使用同一个投影。

## Worker 诊断流

supervisor 启动 worker 时交付独立的私有 Unix socket，worker 主动建立 `WorkerDiagnostics.Report` gRPC 双向流。daemon 从受管连接识别 worker，从业务 IPC 绑定 attempt。首个控制帧下发采集级别，worker 上报阶段、结果和计数。迟到或不合法的记录计入诊断缺口。业务控制与 GRA1 继续走原 IPC，诊断连接和队列独立关闭。
