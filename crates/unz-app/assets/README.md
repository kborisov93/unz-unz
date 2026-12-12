# App pictures

The logo is a close-up of Chili's nose (the dog), cropped to a rounded square.

- `logo.png` (128 px): drawn in the sidebar at 40 px.
- `icon-512.png`: the taskbar icon. On Linux (WSL included) the app copies it to
  `~/.local/share/icons/` and writes `~/.local/share/applications/unz-unz.desktop` at
  start (see `src/desktop.rs`); the desktop finds both through the window's app id.
  WSLg only reads `/usr/share/applications`, so on WSL copy the entry there once:
  `sudo cp ~/.local/share/applications/unz-unz.desktop /usr/share/applications/`
- `icon.ico`: the same for the Windows build, once it's packaged.

They were made from the original photo, which isn't in the repository, by cropping a
957 px square from (235, 0), brightening it (x1.45, contrast x1.2), and toning down the
blue cast the laptop screen put on the nose.
