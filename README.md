# QuackOS

一个微内核实验操作系统，通过 liblinux（用户态 Linux 兼容层）运行linux程序。

## 架构

```
┌──────────────┐
│   bash/echo  │  ← musl 静态链接的 Linux 程序
├──────────────┤
│   liblinux   │  ← 用户态 Linux syscall 兼容层
├──────────────┤
│   微内核      │  ← IPC / 线程调度 / 页表 / 异常处理
├──────────────┤
│   AArch64    │  ← QEMU virt, GICv3, PL011 UART, VirtIO
└──────────────┘
```

## 目录

```
QuackOS/
├── os/                    # 内核 + liblinux
│   ├── arch/aarch64/      # 架构相关（向量表、页表、MMU）
│   ├── common/src/kernel/ # 内核核心（调度、IPC、异常、内存管理）
│   ├── common/src/usr/    # 用户态服务（FS server、进程管理、ELF 加载）
│   └── liblinux/          # Linux syscall 兼容层
├── user/                  # 用户程序
│   ├── helloworld/        # musl hello world
│   └── bash-5.2/          # bash 5.2
└── Makefile               # 构建磁盘镜像
```

## 构建 & 运行

```bash
# 1. 编译内核 + liblinux
cd os && make arm

# 2. 运行（需要 QEMU aarch64）
make run

# 3. 构建磁盘镜像（可选，用于 ext4 根文件系统）
cd .. && make
```

从仓库根目录启动 RV64 时，可以通过 `EXT_DISK` 指定额外的磁盘镜像。它默认为空。
指定镜像后，系统会在启动时把镜像里的 ext4 文件系统挂载到 `/dev/sdb`。

```bash
make run ARCH=rv EXT_DISK=img/sdcard-rv.img
```

进入 Bash 后运行 `/bin/ls /dev/sdb` 查看磁盘内容。镜像需为干净卸载的裸 ext4 卷。

## 运行动态链接的 Linux 程序

RV64 和 AArch64 的 `execve` 支持动态 ELF。把与程序 ABI 匹配的动态链接器放在
`readelf -l` 显示的解释器路径，再把 `readelf -d` 列出的共享库放到来宾系统的库目录，
或通过 `LD_LIBRARY_PATH` 指定位置。程序可以位于外接盘，解释器的绝对路径仍从来宾根目录解析。

例如，`/dev/sdb/musl/entry-dynamic.exe` 使用 RV64 软浮点 ABI，根镜像需要
`/lib/ld-musl-riscv64-sf.so.1`。放入匹配的 musl 运行时后，可以运行下列两个测试。

```bash
cd /dev/sdb/musl
./entry-dynamic.exe snprintf
./entry-dynamic.exe dlopen
```

## 当前状态

- **已支持**：静态链接 musl 程序（bash、helloworld、echo）
- **已支持**：动态链接 ELF、私有文件映射、用户态动态链接器
- **已支持**：fork / exec / wait4 进程模型
- **已支持**：独立地址空间、VirtIO 块设备、ext4 文件系统
- **进行中**：更多 Linux syscall、信号、管道

## 工具链

- Rust (nightly) — 内核 + liblinux
- aarch64-linux-musl-gcc — 用户程序
- QEMU (qemu-system-aarch64) — 模拟器
