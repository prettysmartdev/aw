# The dark take of aw's demo: the README's GIF, the website's dark video and
# the MP4 for posts. Run by scripts/demo.sh, from the repository root.

Output scripts/out/raw/dark.gif
Output scripts/out/raw/dark.mp4
Output scripts/out/raw/dark.webm

Require aw

Set Shell "bash"
Set FontFamily "JetBrains Mono"
Set FontSize 28
Set Width 1280
Set Height 900
Set Padding 40
Set TypingSpeed 45ms
Set Framerate 24
# Catppuccin Mocha on the website's #1b1f22, with a brighter "muted" grey
# (bright black) so dim text stays readable on it.
Set Theme { "name": "aw dark", "background": "#1b1f22", "foreground": "#cdd6f4", "cursor": "#f5e0dc", "selection": "#45475a", "black": "#45475a", "red": "#f38ba8", "green": "#a6e3a1", "yellow": "#f9e2af", "blue": "#89b4fa", "magenta": "#f5c2e7", "cyan": "#94e2d5", "white": "#bac2de", "brightBlack": "#7f849c", "brightRed": "#f38ba8", "brightGreen": "#a6e3a1", "brightYellow": "#f9e2af", "brightBlue": "#89b4fa", "brightMagenta": "#f5c2e7", "brightCyan": "#94e2d5", "brightWhite": "#a6adc8" }

# aw draws its Unicode prompt and symbols only in a UTF-8 locale.
Env LANG "en_US.UTF-8"

Source scripts/demo/steps.tape
