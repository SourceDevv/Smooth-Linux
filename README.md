<h1 align="center">Smooth Linux</h1>

<p align="center">
  A glass shell for KDE Plasma on Wayland
</p>

<p align="center">
  <a href="https://github.com/SourceDevv/Smooth-Linux/actions/workflows/ci.yml"><img src="https://github.com/SourceDevv/Smooth-Linux/actions/workflows/ci.yml/badge.svg" alt="CI status badge"></a>
  <a href="https://github.com/SourceDevv/Smooth-Linux/releases/latest"><img src="https://img.shields.io/github/v/release/SourceDevv/Smooth-Linux" alt="Latest release badge"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-GPL--3.0-blue" alt="GPL-3.0 license badge"></a>
</p>

<p align="center">
  <a href="#install">Install</a> &middot;
  <a href="#features">Features</a> &middot;
  <a href="#shortcuts">Shortcuts</a> &middot;
  <a href="docs/guide.md">Guide</a>
</p>

<p align="center">
  <img src="docs/images/hero.png" alt="A purple desktop with glass pills along the bottom edge, a few open windows and a window preview popup" width="100%">
</p>

Smooth Linux replaces the usual panel with small, floating glass pills. You get a clock, a taskbar with a Start menu, a system pill, virtual desktops and more. It can run next to Plasma's own shell, or take its place. It is written in Rust.

## Features

<table>
  <tr>
    <td align="center" width="50%">
      <img src="docs/images/previews.png" alt="Window previews open above an app in the taskbar" width="100%"><br>
      <b>Window previews</b><br>
      Rest the pointer on an app to see its windows. Click to switch, drag one onto the screen to bring it to this desktop, or hold Ctrl and scroll to change that app's volume.
    </td>
    <td align="center" width="50%">
      <img src="docs/images/start.png" alt="Start menu with a search box, pinned apps and all apps" width="100%"><br>
      <b>Start menu</b><br>
      Pinned apps, recent files and all apps. Search finds apps, settings and files, and works out sums such as 12*7.
    </td>
  </tr>
  <tr>
    <td align="center" width="50%">
      <img src="docs/images/settings.png" alt="Settings window on its Colors page, with background and accent colors" width="100%"><br>
      <b>Settings that apply at once</b><br>
      Size, colors, glass, hiding, and your own keyboard shortcuts.
    </td>
    <td align="center" width="50%">
      <img src="docs/images/menu.png" alt="Right-click menu for an app with pin, settings and close options" width="100%"><br>
      <b>Tidy menus</b><br>
      Right-click an app to pin it, open the settings or close all its windows.
    </td>
  </tr>
</table>

### Also included

- **Quick settings:** Wi-Fi, Bluetooth, sound per app, brightness, night light, battery, KDE Connect, drives and weather.
- **Notifications:** a history, replies, file progress and do not disturb.
- **Time panel:** a calendar, to-dos, a timer and a media player.
- **Island pill:** shows the timer, file jobs and music.
- **Clipboard history:** kept in memory only.
- **System usage:** processor and graphics use and temperature.
- **Desktops:** virtual desktop dots and optional dynamic desktops.
- **Screens:** works on every screen. Pills can be moved, hidden or auto-hidden.

## Install

Requires KDE Plasma 6 on Wayland. The ready-built file is for x86_64 and needs glibc 2.35 or newer, as in Ubuntu 22.04.

### Ready-built

Download `smooth-linux-v0.1.0-x86_64.tar.gz` from the [latest release](https://github.com/SourceDevv/Smooth-Linux/releases/latest), then run:

```sh
tar -xzf smooth-linux-v0.1.0-x86_64.tar.gz
./smooth-linux-v0.1.0-x86_64/smooth-linux --setup
```

### From source

You need Rust, `libdbus-1` and `libxkbcommon`, with their development files.

```sh
git clone https://github.com/SourceDevv/Smooth-Linux.git
cd Smooth-Linux
cargo run --release -- --setup
```

`--setup` opens a window where you choose what the shell takes over: shortcuts, notifications, or all of Plasma's shell. It installs to `~/.local/bin` and starts at login. Use **Remove** in the same window to undo it.

> [!NOTE]
> If you run without Plasma's shell, `smooth-linux --plasma` brings it back at any time.

## Shortcuts

| Keys | Action |
| --- | --- |
| `Super` | Start menu |
| `Meta+1` to `Meta+9` | Open taskbar apps one to nine |
| `Meta+S` | Quick settings |
| `Meta+C` | Time panel |
| `Meta+V` | Clipboard history |

Change them in **Settings > Shortcuts**.

## Learn more

Read the [full guide](docs/guide.md). It covers every pill, the settings and the config file.

## Privacy

Nothing is sent over the network unless you choose a weather city (Open-Meteo) or pick the web result in search (DuckDuckGo, unless you choose another engine). Clipboard and notification history stay in memory and are gone when the shell stops.

## Credits and license

The look follows [Smooth](https://github.com/fursonek/smooth) by fursonek, a Windows 11 shell (GPL-3.0), and parts of its code are ported. Smooth Linux is a separate project and is not affiliated with it.

License: [GPL-3.0-only](LICENSE).
