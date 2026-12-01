# LYYS ML

LYYS MC Launcher，一个用 Rust 编写的 Minecraft 启动器，提供图形界面和命令行两种用法。

## 功能

- 账号：Microsoft 正版登录（设备码流程）与离线账号，可保存多个账号并切换
- 安装：支持原版及 Fabric / Quilt / Forge / NeoForge，多实例安装可并发执行
- 启动：按实例配置 Java、内存与隔离目录，支持全局与单实例覆盖
- 整合包：导入 `.mrpack`、CurseForge 整合包与服务器包，可选安装可选文件
- 内容：在 Modrinth 搜索并下载模组、整合包、资源包、光影与数据包
- 下载缓存：重复安装同一版本或文件时复用本地缓存
- 更新：内置自更新，从 GitHub Releases 检查并安装新版本，安装前校验 SHA256
- 界面：简体中文、繁體中文、English、日本語四种语言

## 下载

从 [Releases](https://github.com/Zecheng-6114/lyys_mc_launcher/releases) 下载对应平台的压缩包：

- Windows：`LYYS-MC-Launcher-<版本>-windows-x86_64.zip`
- Linux：`LYYS-MC-Launcher-<版本>-linux-x86_64.tar.gz`

每个压缩包都附带 `.sha256` 校验文件。文件名带 `-no-update` 的构建关闭了自更新，供包管理器分发使用。版本号含 `-` 的为预发布版本。

## 使用

直接运行程序会打开图形界面。命令行用法：

```bash
# 安装 1.20.1 并带上 Fabric
lyys_mc_launcher install 1.20.1 --loader fabric --name 生存

# 查看已安装的实例
lyys_mc_launcher list

# 启动实例，并临时指定 4 GiB 内存
lyys_mc_launcher launch 1.20.1 --memory 4096

# 账号
lyys_mc_launcher account login          # Microsoft 登录
lyys_mc_launcher account offline Steve  # 添加离线账号
lyys_mc_launcher account list

# 整合包
lyys_mc_launcher modpack info pack.mrpack
lyys_mc_launcher modpack install pack.mrpack

# 配置与更新
lyys_mc_launcher config show
lyys_mc_launcher update --check
```

完整命令见 `lyys_mc_launcher --help`，各子命令同样支持 `--help`。

## 从源码构建

需要 Rust 1.92 或更高版本。Linux 还需安装 GL、X11 与 Wayland 的开发库。

```bash
cargo build --release --locked
```

构建、测试与发布流程详见 [CONTRIBUTING.md](CONTRIBUTING.md)。

## 数据目录

配置、缓存和日志默认保存在启动器工作目录下的 `.lyysml/`，可通过环境变量 `LYYS_DATA_DIR` 指定其他位置。`launcher.log` 记录启动、安装与运行错误，便于排查问题。

## 许可证

[GPL-3.0](LICENSE)
