# 当前工作状态（2026-12-08）

## riscv64 支持进展

### 已完成并验证
- qlibc 多架构：`os/qlibc/src/syscall.rs`（`do_svc` 按 `#[cfg(target_arch)]` 区分 `svc #1` / `ecall`）+ `proc.rs` 的 `wait4`。
- liblinux rv：代码与 rv 二进制已具备。
- 内核启动修复：
  - `os/common/src/usr/init.rs`：virtio 基址按架构区分（arm `0x0a000000` / rv `0x10001000`）。
  - `os/Makefile`：rv QEMU 参数补 `-drive ... -device virtio-blk-device,bus=virtio-mmio-bus.0`（rv virtio-mmio 在 `0x10001000`，DTB dump 确认）。
- 7 个原生程序 rv 移植：rv `_start` 汇编 + `riscv64gc-unknown-quackos.json`（含 `llvm-abiname: lp64d`）+ Makefile 架构化。
- `update-bin.sh` 架构化；镜像命名 `image-$(ARCH).img`。

### RV64 启动与验证

QEMU virt 上，QuackOS 能挂载 ext4，启动静态链接的 RV64 bash，并通过串口显示交互式提示符和执行命令。

- 静态 glibc Linux 测试程序连续执行两次，均打印 `QUACK_LINUX_EXEC_OK`，bash 均读到退出码 `23`。
- 独立汇编测试在 `clone` 和 `wait4` 前后检查 `t0/t1/t2/t6`、浮点寄存器和 RVV 寄存器。默认 CPU 配置和 `vlen=256` 均通过。
- 重新编译了 7 个原生工具。通过串口运行了 `/bin/echo`、`/bin/ls /bin` 和 `/bin/sudo /bin/echo`。
- `make rv` 和 `make arm` 构建通过。两种架构均验证了启动提示符、退格编辑、重复执行命令，以及切换目录后更新提示符。

本机的 `image-rv.img` 已包含用新版 qlibc 编译的原生工具。用 `make run ARCH=rv` 启动。提示符修复随内核内嵌的 liblinux 构建。

- bash 必须 strip：6.4MB 未 strip 会 OOM（`HEAP_SIZE = 8MB`），strip 后 1.89MB 正常。

## 已修复的陷阱 / 上下文切换 / syscall bug

按排查顺序，一共修了 5 个：

1. **`trap.S` `run_user` 的 sscratch/sp 写错**（第一次进用户态）：
   - 用户 sp 存进 `t2`（=x7），被后面的 `ld x7, 152(a0)` 覆盖；
   - `csrw sscratch, t2` 设成垃圾；`sp` 从没切成用户栈。
   - 修：删 `ld t2,24(a0)`/`csrw sscratch,t2`，在 `a0` 被覆盖前加 `ld sp,24(a0)`。

2. **ecall 后 sepc 未 +4**：aarch64 的 `svc` 硬件自动 PC+4，RISC-V 的 `ecall` 不会。修：`common/src/kernel/trap` 处理用户态 `ecall` 时将返回 PC 推进 4 字节。

3. **`HANDLE_KERNEL_SYNC` 一直是 None（handler 没装好）** —— 这才是最初 panic 的真正根因：
   - `arch/riscv64/src/base/trap/handler.rs` 的 `static mut HANDLE_*: Option<TrapFn>` 在 rlib 多 codegen-unit 下被复制，`set_trap_fns` 写的副本和 `trap_handler` 读的副本不是同一个。
   - 修：改成不可变 `static AtomicUsize` + `store/load` + `transmute`。

4. **原生/Linux syscall 无区分**：rv 的 `ecall` 没有 svc 立即数，`esr_el1_read()` 合成的 svc_imm 恒为 0，导致所有 ecall 都被当成 Linux syscall 反射。
   - 早期使用 `a6 == 1` 做区分，实测会误判 Linux syscall。现在由 qlibc 和 liblinux 将原生调用的 `a7` 最高位置 1，`common/src/kernel/trap` 识别并去掉该标记。

5. **`switch.S` 的 TaskContext 布局错位（tf_ptr=0）**：
   - `elf_loader`(common) 按 aarch64 布局假设 `0x08=x19`、`0x10=x20`，但 riscv64 的 `switch.S` 把 callee-saved 按 `s0,s1,s2,...` 顺序排，导致 `get_tf_ptr()`(读 x20) 拿到 0。
   - 修：`switch.S` 改成 `s3(x19)→0x08`、`s4(x20)→0x10`，并把 satp 存/恢复到 `0x78`（PA 与 satp 编码互转）。

## 已修复：页表管理（Sv39 版本）

`common/src/kernel/bmm/mod.rs` 的 `create_kernel_mapped_page_table` 原来硬编码 aarch64 的 4 级页表描述符。已给 riscv64 加了一份 Sv39 版本（`#[cfg(target_arch = "riscv64")]`），用 `get_entry_at_level_mut(vpn, 1)` 建 2MB 超级页：

- RAM 512MB：0x8000_0000–0xA000_0000，256 个 2MB 超级页，RWX 内核态（identity）。
- MMIO：PLIC 0x0C00_0000、UART+virtio 0x1000_0000，2MB 超级页，RW 内核态（不执行）。

配合 `switch.S` 的 satp 切换（存/恢复在 0x78，PA 与 satp 编码互转），现在切到隔离页表不再崩，`thread_trampoline` 能拿到正确的 tf_ptr（`[tramp] enter tf=0x9fcc5e60`）。

## 本轮修复

- RV64 用户栈位于 Sv39 范围内，栈顶为 `0x7fff_f000`。trap 入口在使用临时寄存器前保存它们，返回时恢复 GPR、用户栈和 TLS。原生调用处理期间使用 `sstatus.SUM` 访问用户页。
- 镜像的 bash 在 glibc 初始化时执行 RVV 指令。为支持它，内核启用了硬件支持的用户浮点和向量状态，并在调度和 `clone` 时保存状态，在 `exec` 时清理状态。向量寄存器长度最多支持 512 位。
- 低地址上的 liblinux 映射会被 bash 的 `brk` 增长改写。RV64 将 liblinux 移到 `0x20_0020_0000`，BootInfo 使用独立的 `0x20_0000_0000` 页。
- `clone` 和 `exec` 使用 Sv39 页表遍历复制用户页及权限。RV64 的 Linux `clone` 参数按 ABI 传递 TLS 和 child TID。串口读写使用 QEMU virt 的 NS16550。
- liblinux 从内核获取单调时钟，避免 glibc 在以时间初始化 malloc 时循环。Linux 启动栈为 argv、环境、auxv 与 `AT_RANDOM` 留出空间。逐次 trap、syscall 和文件读取的临时日志已移除。

## 串口提示符

- 当前 RV64 bash 的 glibc 使用 `TCGETS2` 检测终端，并用 `TCSETSW2` 切换 readline 的输入模式。liblinux 支持 44 字节的 `termios2`，同时为旧版 ioctl 保留 36 字节的 `termios` 接口。
- readline 通过 `pselect6` 等待输入。liblinux 查询 UART 接收状态，字符由后续的 `read` 读取。RV64 静态测试验证了终端设置、等待超时和无效文件描述符返回值。
- `stat` 返回实际 inode 和文件类型，`newfstatat(AT_FDCWD, ...)` 相对于当前目录解析路径。bash 在 `cd /bin` 后显示 `/bin $ `，回到根目录后显示 `/ $ `。

## RV64 原生 trap 帧（2026-12-09）

- RV64 trap 入口按原生寄存器顺序保存 GPR、`sepc`、`sstatus`、`stval` 和 `scause`。汇编偏移由 Rust 的 `TrapFrame` 字段布局生成。
- `os/common/src/kernel/trap` 负责将 RV64 帧转换为现有 syscall 分发与 liblinux 反射接口，并根据原始 `scause` 解码异常。创建用户线程与 `clone` 时在内核栈上写入对应架构的用户上下文。
- QEMU 已验证 RV64 GPR、TLS、浮点和向量寄存器恢复，`clone`、`wait4` 与写页错误诊断。RV64 和 AArch64 均通过 bash 启动、`ls` 和目录切换检查。

## 分页检查后的修复

- RV64 按 VA 刷新 TLB 使用 `sfence.vma va, x0`。原生内存 syscall 和 ELF 映射按目标架构校验用户地址。
- 两套页表遍历遇到现有块映射都会返回冲突。ARM64 进程页表的恒等映射覆盖实际配置的 512 MiB RAM，保留其上方未占用的虚拟地址，并带上 GIC、UART 和 VirtIO 的设备描述符。
- QEMU 上两套镜像均验证了地址上界、大页冲突、失败回滚、普通映射和重映射。通过 QEMU monitor 核对了 ARM64 进程页表的设备描述符。

## Linux 定时器与信号

- RV64 外接盘中的 musl 和 glibc 版 `dhry2reg 5` 均已通过 QEMU 验证。程序注册 `SIGALRM` 并启动 `ITIMER_REAL` 后，即使持续在用户态计算，也会在定时器到期时进入信号处理函数、打印计数并退出。
- RV64 和 AArch64 均已验证信号屏蔽与待处理状态、备用信号栈、信号返回、睡眠中断和周期定时器。已验证 `fork` 后子进程的定时器清零，以及 `exec` 后保留定时器和信号掩码。
- 信号发送目前支持给自身发送信号。跨进程和进程组投递、子进程退出时的 `SIGCHLD` 通知，以及 `ITIMER_VIRTUAL` 和 `ITIMER_PROF` 尚未实现。

## 当前边界

- RV64 和 AArch64 在 QEMU 上验证了 glibc 的 PIE、非 PIE 和 `dlopen`。RV64 也验证了外接盘中 musl 测试程序的 `snprintf` 和 `dlopen`。运行时库由来宾镜像提供。
- 文件 `mmap` 支持预读的 `MAP_PRIVATE` 映射。musl 的多线程 TLS 测试仍会卡住。
- `CLOCK_REALTIME` 当前使用系统运行时间。`getrandom` 在请求非零字节时返回 `ENOSYS`，`AT_RANDOM` 仍使用既有的固定启动字节。
- 内核堆仍为 8 MiB。RV64 镜像使用 strip 后的 bash，约 1.89 MB。`sudo` 保留既有的 64 KiB ELF 缓冲上限。
