# Pumpkin-TwinStar

[双子星 TwinStar](https://github.com/BaiLingzako/TwinStar) 的 Minecraft Java 26.4.1 服务端分支。当前提供开发源码，验证环境为 Windows x64。请在独立的测试世界使用。

| 要做的事 | 入口 |
| --- | --- |
| 搭建或更新服务器 | [配套构建、服务端设置和安装](https://github.com/BaiLingzako/TwinStar/blob/main/docs/BUILD.md) |
| 编写插件和客户端模组 | [作者手册](https://github.com/BaiLingzako/TwinStar/blob/main/kit/README.md) · [本分支的 WIT 接口](crates/pumpkin-plugin-api/wit/plugin.wit) |
| 审查性能 | [同基点对照与限制](https://github.com/BaiLingzako/TwinStar/blob/main/docs/VALIDATION.md) · [原生事件与并行条件](https://github.com/BaiLingzako/TwinStar/blob/main/kit/PERFORMANCE.md) |

## 选择配套提交

先检出所需的 TwinStar 版本，再按那一版的 [pumpkin.rev](https://github.com/BaiLingzako/TwinStar/blob/main/pumpkin.rev) 检出本仓库。请配套使用对应的 `twinstar.dll`、`twinstar.jar` 和作者 SDK。一般作者通过 SDK 构建自己的插件和模组即可。

以 [Pumpkin-MC/Pumpkin 的 cfe644483](https://github.com/Pumpkin-MC/Pumpkin/commit/cfe644483a030140832c6e6812d5942319f71b3d) 为基础，分支在世界加载前登记作者声明的类型，在客户端进入世界前核对组合，并将自定义类型接入存档、区块、库存和实体等路径。插件仍然调用 Pumpkin 原生 API，作者自行实现玩法。变动始于 2026-12-30，最近一次同步于 2026-12-31。保留上游 [GPL-3.0 许可](LICENSE) 和各组件随附的许可。

要核对当前检出的修改范围，可以在仓库根目录运行以下命令。第一条统计已有文件，第二条列出新增文件。

```powershell
git diff --stat --diff-filter=M cfe644483a030140832c6e6812d5942319f71b3d HEAD -- crates tools
git diff --name-only --diff-filter=A cfe644483a030140832c6e6812d5942319f71b3d HEAD -- crates tools
```

**以下为上游项目介绍。** 其中的安装脚本、下载和构建状态指向原版 Pumpkin。双子星用户请使用上方配套构建说明。

---

<div align="center">

# Pumpkin

[![CI](https://github.com/Pumpkin-MC/Pumpkin/actions/workflows/rust.yml/badge.svg)](https://github.com/Pumpkin-MC/Pumpkin/actions/workflows/rust.yml)
[![Matrix](https://img.shields.io/matrix/pumpkin:pumpkinmc.org?server_fqdn=matrix.pumpkinmc.org&fetchMode=summary&label=Matrix&logo=matrix&logoColor=ffffff&color=0DBD8B)](https://matrix.to/#/#pumpkin:pumpkinmc.org)
[![Discord](https://img.shields.io/discord/1268592337445978193.svg?label=&logo=discord&logoColor=ffffff&color=7389D8&labelColor=6A7EC2)](https://discord.gg/wT8XjrjKkf)
[![License: GPL](https://img.shields.io/badge/License-GPLv3-yellow.svg)](https://opensource.org/licenses/gpl-3-0)

[Website](https://pumpkinmc.org/) • [Download](https://pumpkinmc.org/download/) • [Docs](https://docs.pumpkinmc.org/) • [Matrix](https://matrix.to/#/#pumpkin:pumpkinmc.org) • [Discord](https://discord.gg/wT8XjrjKkf)

</div>

[Pumpkin](https://pumpkinmc.org/) is a Minecraft server built entirely in Rust, offering a fast, efficient,
and customizable experience. It prioritizes performance and player enjoyment while adhering to the core mechanics of the game.
<div align="center">

![Pumpkin Chunk Loading](./assets/pumpkin-chunk-loading.webp)

</div>

> [!IMPORTANT]
> Pumpkin is currently under heavy development.
>
> [See what needs to be done before the 1.0.0 Release](https://github.com/Pumpkin-MC/Pumpkin/issues/449)

## Quick Start

Install on Linux / macOS:

```sh
curl -sSfL https://pumpkinmc.org/install.sh | sh
```

Or grab a prebuilt binary from the [Download page](https://pumpkinmc.org/download/) (also available on [GitHub Releases](https://github.com/Pumpkin-MC/Pumpkin/releases)). See the [Quick Start guide](https://docs.pumpkinmc.org/#quick-start) and [Documentation](https://docs.pumpkinmc.org/) for setup details.

Prebuilt Linux binaries require glibc. Alpine Linux uses musl, so the binaries do not run on a standard Alpine installation. On an Alpine host with Docker, use the [official Pumpkin container image](https://docs.pumpkinmc.org/#docker), which includes a glibc-based userspace.

## Goals

- **Performance**: Leveraging multi-threading for maximum speed and efficiency.
- **Compatibility**: Supports the latest Java & Bedrock Minecraft server version while adhering to vanilla game mechanics.
- **Security**: Prioritizes security by preventing known security exploits.
- **Flexibility**: Highly configurable, with the ability to disable unnecessary features.
- **Extensibility**: Provides a foundation for plugin development.

## Features

- [x] Configuration (toml)
- [Tracking: Protocol](https://github.com/Pumpkin-MC/Pumpkin/issues/1401)
  - [x] Server Status/Ping
  - [x] Encryption
  - [x] Packet Compression
  - [x] Java Edition
  - [x] Bedrock Edition (W.I.P)
  - ...
- [Tracking: World](https://github.com/Pumpkin-MC/Pumpkin/issues/1403)
  - [x] Player Tab-list
  - [x] Scoreboard
  - [x] World Loading
  - [x] World Time
  - [x] World Borders
  - [x] World Saving
  - [x] Lighting
  - [x] Entity Spawning
  - [x] Bossbar
  - [x] Chunk Loading (Vanilla, Linear, Pump)
  - [Chunk Generation](https://github.com/Pumpkin-MC/Pumpkin/issues/36)
  - [x] Chunk Saving (Vanilla, Linear, Pump)
  - [Redstone](https://github.com/Pumpkin-MC/Pumpkin/issues/1402)
  - [x] Liquid Physics
  - ...
- [Tracking: Player](https://github.com/Pumpkin-MC/Pumpkin/issues/1405)
  - [x] Skins
  - [x] Teleport
  - [x] Movement
  - [x] Animation
  - [x] Inventory
  - [Combat](https://github.com/Pumpkin-MC/Pumpkin/issues/1404)
  - [x] Experience
  - [x] Hunger
  - [X] Off Hand
  - [X] Advancements (W.I.P)
  - [x] Eating
  - ...
- Entities
  - [x] Non-Living (Minecart, Eggs...) (W.I.P)
  - [x] Entity Effects
  - [x] Players
  - [x] Mobs (W.I.P)
  - [x] Animals (W.I.P)
  - [Entity AI](https://github.com/Pumpkin-MC/Pumpkin/issues/1406)
  - [x] Boss (W.I.P)
  - [x] Villagers (W.I.P)
  - [X] Entity Saving
- Server
  - [Plugins](https://github.com/Pumpkin-MC/Pumpkin/issues/1407)
  - [x] Query
  - [x] [Minecraft Server Management Protocol (MSMP)](https://minecraft.wiki/w/Minecraft_Server_Management_Protocol)
  - [x] Inventories
  - [x] Particles
  - [x] Chat
  - [Commands](https://github.com/Pumpkin-MC/Pumpkin/issues/15)
  - [x] Permissions
  - [x] Translations
- Proxy
  - [x] [BungeeCord](https://github.com/SpigotMC/BungeeCord)
  - [x] [BungeeGuard](https://github.com/lucko/BungeeGuard)
  - [x] [Velocity](https://github.com/PaperMC/Velocity)

<!-- Check out our [Github Project](https://github.com/orgs/Pumpkin-MC/projects/3) to see current progress. -->

## Contributions

Contributions are welcome! See [CONTRIBUTING.md](CONTRIBUTING.md)

## Communication

Consider joining [our Matrix space](https://matrix.to/#/#pumpkin:pumpkinmc.org) (or alternatively [our Discord server](https://discord.gg/wT8XjrjKkf), which is bridged with Matrix) to stay up-to-date on events, updates, and connect with other members.

## Funding

If you want to fund me and help the project, check out the [Donation Page](https://pumpkinmc.org/donate/).

## License & Attribution

* **Pumpkin Server**: Licensed under the [GNU General Public License v3.0 (GPLv3)](LICENSE).
* **Plugin API (`pumpkin-plugin-api` & `pumpkin-plugin-wit`)**: Dual-licensed under [MIT](crates/pumpkin-plugin-api/LICENSE-MIT) OR [Apache-2.0](crates/pumpkin-plugin-api/LICENSE-APACHE) for maximum flexibility when writing plugins.
* **Third-Party Assets & Data**: Bedrock mappings, protocol conversion data, and Minecraft assets are subject to their respective licenses and attribution terms. See [assets/NOTICE.md](assets/NOTICE.md) for full details.
