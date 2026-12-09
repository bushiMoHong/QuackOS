| nr  | 名称                         | x0        | x1        | x2        | x3                          | 说明                           |
| --- | ---------------------------- | --------- | --------- | --------- | --------------------------- | ------------------------------ |
| 1   | `sys_map_page`               | vaddr     | prot      | mode      | –                           | 映射一页物理内存               |
| 2   | `sys_unmap_page`             | vaddr     | –         | –         | –                           | 取消映射并释放                 |
| 3   | `sys_ipc_send`               | ch        | msg_ptr   | msg_len   | –                           | 发送 IPC 消息                  |
| 4   | `sys_ipc_recv`               | ch        | buf_ptr   | buf_len   | –                           | 接收 IPC 消息                  |
| 5   | `sys_ipc_call`               | ch        | send_ptr  | send_len  | recv_buf, recv_len          | 同步 IPC（send+recv）          |
| 6   | `sys_create_thread`          | entry     | stack_top | arg       | –                           | 创建用户线程                   |
| 7   | `sys_exit_thread`            | exit_code | –         | –         | –                           | 退出当前线程                   |
| 8   | `sys_register_linux_handler` | handler   | save_area | stack_top         | –                           | 注册 Linux syscall 反射入口    |
| 9   | `sys_linux_syscall_done`     | ret_val 或 signo | state | mode | fp | 完成 Linux syscall，或在 mode 为 1 时进入信号处理函数 |
| 10  | `sys_yield`                  | –         | –         | –         | –                           | 让出 CPU                       |
| 11  | `sys_console_write`          | buf       | len       | –         | –                           | UART 输出                      |
| 12  | `sys_mprotect`               | vaddr     | prot      | –         | –                           | 修改页权限                     |
| 14  | `sys_clone`                  | flags     | child_sp  | par_tid   | child_tid, tls              | 创建进程（fork）               |
| 15  | `sys_console_read`           | buf       | len       | –         | –                           | UART 输入（非阻塞）            |
| 16  | `sys_exec`                   | elf_ptr   | elf_len   | stack_top | bootinfo                    | 替换地址空间（execve）         |
| 17  | `sys_wait4`                  | –         | –         | –         | –                           | 等待子进程退出                 |
| 18  | `sys_create_notification`    | –         | –         | –         | –                           | 创建通知对象                   |
| 19  | `sys_notify_send`            | nid       | –         | –         | –                           | 发送通知                       |
| 20  | `sys_notify_wait`            | nid       | –         | –         | –                           | 等待通知                       |
| 21  | `sys_irq_register`           | irq_num   | –         | –         | –                           | 注册 IRQ 通知                  |
| 22  | `sys_irq_ack`                | irq_num   | –         | –         | –                           | IRQ EOI 确认                   |
| 23  | `sys_ipc_recv_timeout`       | ch        | buf       | len       | timeout_ms                  | 接收 IPC（带超时）             |
| 24  | `sys_ipc_call_timeout`       | ch        | send_ptr  | send_len  | recv_buf, recv_len, timeout | 同步 IPC（带超时）             |
| 25  | `sys_cspace_mint`            | obj_id    | cap_type  | rights    | –                           | 创建能力                       |
| 26  | `sys_cspace_derive`          | src_cptr  | rights    | –         | –                           | 派生能力                       |
| 27  | `sys_cspace_revoke`          | cptr      | –         | –         | –                           | 撤销能力                       |
| 28  | `sys_cspace_move`            | src       | dest      | –         | –                           | 移动能力                       |
| 29  | `sys_cspace_delete`          | cptr      | –         | –         | –                           | 删除能力                       |
| 30  | `monotonic_time_ns` | – | – | – | – | 返回单调时钟纳秒数 |
| 31  | `console_read_ready` | – | – | – | – | 查询控制台是否可读 |
| 32  | `sys_linux_real_timer` | mode | value_ns | interval_ns | output | 查询或设置定时器，以及查询或取走待处理的到期信号 |
| 33  | `sys_check_user_memory` | addr | len | write | – | 校验用户缓冲区访问权限 |
| 34  | `restore_signal_state` | state | fp | – | – | 从用户信号帧恢复扩展寄存器 |
| 35  | `sys_linux_cpu_times` | output | – | – | – | 读取当前任务及已回收子进程的用户态和内核态 CPU 时间 |
| 36  | `poll_child` | tid | – | – | – | 非阻塞回收子进程，tid 为零时匹配任意子进程 |

`sys_map_page` 的 `mode` 为 0 时保留已有物理页并更新权限，为 1 时仅分配新页，为 2 时替换已有用户页。
`sys_exec` 的可选参数 `x4`、`x5` 分别传递用户态动态链接器的 ELF 缓冲地址和长度。`x4` 为 0 表示静态程序。
