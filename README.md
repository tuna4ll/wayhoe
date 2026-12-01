# Wayhoe

# This project is fully vibecoded.

A Wayland compositor with a macOS Tahoe–style desktop, built on [Smithay](https://github.com/Smithay/smithay).

- Liquid Glass panels (GLSL: blurred backdrop, tint, specular rim, edge refraction)
- Transparent menu bar with drop-down menus, clock, Wi‑Fi and Control Center buttons
- Floating Dock: magnification, tooltips, running dots, launch bounce, Trash
- Server-side title bars with traffic lights; rounded corners and soft shadows for every window
- Drag to screen edges/corners to tile, top edge to zoom, Super+←/→/↑/↓
- Control Center: Wi‑Fi, Bluetooth, Focus (Do Not Disturb), Appearance, Sound, Display
- Notification banners + Notification Center (`org.freedesktop.Notifications`)
- Super+Tab app switcher, Super+Space Spotlight launcher with "Ask Claude"
- Spaces (virtual desktops) and Mission Control, Apps grid (Launchpad)
- Lock screen (PAM) with idle lock, login screen for greetd (`--greeter`)
- System Settings app (`wayhoe-settings`), Now Playing (MPRIS)
- Desktop widgets you can drag around: clock, calendar, Up Next (`.ics` files), weather
  (Open-Meteo, set `weather_location`), batteries, CPU/memory; right-click the desktop → Edit Widgets…
- Spotlight also finds files in your home folder
- Screenshots (Shift+Super+3/4/5), clipboard history, volume/brightness HUD
- Polkit agent, screenshot portal, `wayhoe msg` control socket, live config reload
- Notification action buttons, per-app window position memory
- Window animations: zoom-in open, minimize into the Dock icon and back, boot fade-in
- Hot corners (top-left Mission Control, bottom-right Apps by default), shake the mouse
  to find the pointer, `theme = "auto"` (dark 19:00–07:00), notification sound
- Accessibility: screen zoom, inverted colors, reduce transparency, `cursor_size`
- Quick Look (`wayhoe-quicklook FILE...`): images, text, file info
- Files (`wayhoe-files`): Finder-style sidebar, icon/list views, thumbnails, drag to move,
  Space for Quick Look, Super+Backspace to Trash (put `wayhoe-files` in `dock` to use it)
- Window ▸ Arrange Left & Right / in Thirds / in Quarters (`wayhoe msg arrange halves|thirds|quarters`)
- Do Not Disturb on a schedule (`dnd_from`/`dnd_to`), Notification Center grouped by app
- Stage Manager (Control Center or `wayhoe msg stage-manager`): other apps wait as thumbnails on the left
- Global menu: Qt/KDE apps' own menus in the menu bar (DBusMenu via org_kde_kwin_appmenu)
- Control Center lists: Wi-Fi networks with password entry, Bluetooth pairing, sound output/input
- Screen sharing through wlr-screencopy (needs `xdg-desktop-portal-wlr`), HiDPI and
  multiple monitors (`[[outputs]] scale`), keyboard layout indicator in the menu bar
- Light and dark appearance, generated wallpaper (or your own image)
- TTY (DRM/KMS + libinput + libseat), nested (winit) and headless backends
- xdg-shell, xdg-decoration, layer-shell, dmabuf, explicit sync, viewporter,
  fractional-scale, pointer constraints, relative pointer, cursor-shape, data-control, …
- X11 apps through Wayhoe's own Xwayland window manager (title bars, Dock, clipboard);
  falls back to [xwayland-satellite](https://github.com/Supreeeme/xwayland-satellite) without Xwayland

No Apple fonts, icons or wallpapers are shipped. Wayhoe uses what is installed on
your system: SF Pro if you have it (otherwise Inter / any sans-serif), the
`WhiteSur` icon and cursor themes if present (otherwise hicolor/breeze).

## Build

    cargo build --release

Needs: Rust, libseat, libinput, libudev, mesa/libgbm, libxkbcommon, fontconfig (`fc-match`).

## Try it inside your current desktop (safe)

    cargo run --release -- --winit -c konsole

## Run as a real session (TTY)

1. Switch to a free console: **Ctrl+Alt+F3**, log in.
2. Run `./resources/wayhoe-session` (logs go to `~/.local/state/wayhoe/wayhoe.log`).
3. Leave with **Shift+Super+Q** or **Ctrl+Alt+Backspace**; switch VTs with **Ctrl+Alt+F1…F12**.

To list it in your display manager, copy `resources/wayhoe.desktop` to
`/usr/share/wayland-sessions/` and `resources/wayhoe-session` plus the binary
into your `PATH` (not done automatically).

X11 apps (Steam, older programs) need the `xorg-xwayland` package.

## Keyboard (Super = ⌘)

| Keys | Action |
|---|---|
| Super+Space | Spotlight |
| Super+Tab / Alt+Tab (+Shift: back) | switch apps (release to pick) |
| Super+\` / Alt+\` | next window of the same app |
| Ctrl+Super+↓ | App Exposé (the app's windows) |
| Super+D | show desktop / bring windows back |
| Super+E | Files |
| Super+L, Ctrl+Super+Q | lock screen |
| Alt+F4 | close window |
| Print (+Shift region, +Ctrl clipboard) | screenshot |
| Shift+Super+6 | start / stop screen recording (.mp4 on the Desktop, needs ffmpeg) |
| Super+Q / Super+W | quit app / close window |
| Super+M / Super+H / Super+Alt+H | minimize / hide app / hide others |
| Ctrl+Super+F | full screen |
| Super+← / → / ↑ / ↓ | tile left / right / zoom / restore-or-minimize |
| Super+Return | terminal |
| Super+A / F4 | Apps grid |
| Ctrl+Super+↑ / F3 / 3-finger swipe up | Mission Control |
| Super+1…9, Ctrl+Super+←/→, 4-finger swipe | switch desktop |
| Super+Alt+1…9 | move window to desktop |
| Shift+Super+3 / 4 (+Ctrl = clipboard) | screenshot screen / region |
| Super+Shift+V | clipboard history |
| Super+drag | move a window from anywhere |
| Option+Super+= / - (TR-Q: * / -) | zoom in / out around the pointer |
| Ctrl+Option+Super+8 | invert colors |
| Shift+Super+Q, Ctrl+Alt+Backspace | log out |

## Login screen (optional)

Install `greetd`, copy `resources/greetd/config.toml` to `/etc/greetd/config.toml`,
disable your current display manager and enable `greetd`. Not done automatically:
it replaces how you log in.

## Control

    wayhoe msg help        # theme, lock, screenshot, workspace, volume, outputs, ...

## Configuration

Copy `config.example.toml` to `~/.config/wayhoe/config.toml`.

A distribution can set its own defaults in `/etc/xdg/wayhoe/config.toml` (each
directory of `$XDG_CONFIG_DIRS`); the user's file overrides them setting by
setting. A setting Wayhoe cannot use is skipped, the rest still apply, and a
notification says which one it was.

## Memory

Idle ~160 MB RSS, of which ~57 MB is the NVIDIA driver and ~40 MB shared libraries;
Wayhoe's own heap is ~35 MB. `WAYHOE_MEMLOG=1` logs RSS at each startup stage.

## Testing

    cargo test          # unit tests + headless end-to-end tests (needs /dev/dri/renderD*)

`wayhoe msg fps` shows a frame-timing HUD, `wayhoe msg frame-stats` prints
render times and dropped frames; `WAYHOE_FRAMELOG=1` logs every slow frame.
    WAYHOE_SCRIPT=script.txt cargo run -- --headless 1920x1080 -c "mpv av://lavfi:testsrc"

Script lines: `move X Y`, `click X Y [right]`, `drag X1 Y1 X2 Y2 [hold]`,
`release`, `key super+space`, `type TEXT`, `wait MS`, `shot FILE.png`,
`stats FILE.json`, `fps`, `exit`.

## Credits

The skeleton and the DRM backend are adapted from Smithay's `smallvil` and
`anvil` (MIT, see `LICENSE-SMITHAY.txt`).
