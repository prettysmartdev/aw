# The light take of aw's demo: the website's light video. Run by
# scripts/demo.sh, from the repository root.

Output scripts/out/raw/light.mp4
Output scripts/out/raw/light.webm

Require aw

Set Shell "bash"
Set FontFamily "JetBrains Mono"
Set FontSize 28
Set Width 1280
Set Height 900
Set Padding 40
Set TypingSpeed 45ms
Set Framerate 24
# Catppuccin Latte on the website's #f5f6f3, with its pale colours darkened
# (yellow, green, cyan, magenta and both whites) so text in every colour
# stays readable on the light background.
Set Theme { "name": "aw light", "background": "#f5f6f3", "foreground": "#4c4f69", "cursor": "#dc8a78", "selection": "#ccd0da", "black": "#5c5f77", "red": "#d20f39", "green": "#2f7f1f", "yellow": "#a86d0c", "blue": "#1e66f5", "magenta": "#8839ef", "cyan": "#12797f", "white": "#6c6f85", "brightBlack": "#6c6f85", "brightRed": "#d20f39", "brightGreen": "#2f7f1f", "brightYellow": "#a86d0c", "brightBlue": "#1e66f5", "brightMagenta": "#8839ef", "brightCyan": "#12797f", "brightWhite": "#7c7f93" }

# aw draws its Unicode prompt and symbols only in a UTF-8 locale.
Env LANG "en_US.UTF-8"

Source scripts/demo/steps.tape
