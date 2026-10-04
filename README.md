# self-replace-safe

替换正在运行的可执行文件，并清理自更新留下的临时文件。

```rust
// 替换当前程序，成功后拉起新进程并退出。
self_replace_safe::replace(&new_executable)?;

// 每次启动时调用一次，清掉上一次留下的旧版本文件。
self_replace_safe::clean_leftovers();
```

## 为什么不用 self-replace

`self-replace` 在 Windows 上把删旧文件的钩子注册在 `.CRT$XCV` 初始化表里，靠 CRT 启动时执行。
用它做自更新时遇到过程序目录和临时目录残留 `.<程序名>.<随机串>.__relocated__.exe`、
`.__selfdelete__.exe` 这类临时文件的问题。清理依赖 CRT 初始化钩子不好排查也不好保证，
所以这里换一套不依赖链接器行为的做法。

这个 crate 不依赖任何链接器特性：

* Windows：把运行中的 exe 改名，再把新文件放到原路径；被改名下来的旧文件由下一次启动时的
  `clean_leftovers()` 删除（旧进程可能还没退干净，会重试）。
* Unix：在同一个目录写一份新文件再原子改名覆盖，运行中的进程继续跑旧的 inode，不需要清理。

macOS 的 `.app` 要整体替换并重新签名，不在这个 crate 范围内。
