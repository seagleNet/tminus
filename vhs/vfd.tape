Output assets/vfd.gif
# vhs/common.tape, but bigger: room for the segment look in half blocks (vhs
# ignores a Set after the commands that common.tape runs). Keep the two in step.
Set Shell bash
Set FontFamily "Hack Nerd Font Mono"
Set FontSize 16
Set Width 1280
Set Height 640
Set Padding 20
Set Framerate 25
Set TypingSpeed 40ms
Set Theme { "name": "tokyo-night", "background": "#1a1b26", "foreground": "#c0caf5", "cursor": "#c0caf5", "selection": "#33467c", "black": "#15161e", "red": "#f7768e", "green": "#9ece6a", "yellow": "#e0af68", "blue": "#7aa2f7", "magenta": "#bb9af7", "cyan": "#7dcfff", "white": "#a9b1d6", "brightBlack": "#414868", "brightRed": "#f7768e", "brightGreen": "#9ece6a", "brightYellow": "#e0af68", "brightBlue": "#7aa2f7", "brightMagenta": "#bb9af7", "brightCyan": "#7dcfff", "brightWhite": "#c0caf5" }

# Only the built-in themes: no config (fresh HOME), no Omarchy themes from
# this machine. Each tape then sets its flags in a hidden alias so the
# command shown stays short.
Hide
Type `export PATH="$PWD/target/release:$PATH" HOME=$(mktemp -d) XDG_STATE_HOME=/nonexistent OMARCHY_PATH=/nonexistent PS1='$ '; clear`
Enter
Sleep 500ms
Show
Hide
Type `alias t-='command t- --vfd-panel --effect wipe,decrypt,print --every 4'; clear`
Enter
Sleep 300ms
Show

Type "t- 25m --font vfd"
Sleep 400ms
Enter
Sleep 12s
Type "q"
Sleep 300ms
Type "t- 25m --font vfd --vfd-style segment"
Sleep 400ms
Enter
Sleep 7s
Type "q"
Sleep 300ms
