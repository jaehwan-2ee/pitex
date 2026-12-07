# Keyboard shortcuts

[Main README](../../README.md) · [SyncTeX](../features/live-compile/README.md#forward-and-inverse-synctex)

App shortcuts can be changed or unbound in **Settings → Keyboard Shortcuts** (`⌘,` / `Ctrl+,`). Editor-local keys such as `Tab` and `Shift+Return` are fixed.

| Action | macOS | Linux / Windows |
|---|---|---|
| Build / cancel build | `⌘B` or `⇧↩` (in editor) / `⌘.` | `Ctrl+B` or `Shift+Enter` (in editor) / `Ctrl+.` |
| Run custom command | `⌃⌘B` | `Ctrl+Alt+B` |
| Pin build target | `⌘⇧P` | `Ctrl+Shift+P` |
| Quick Open (project file) | `⌘P` | `Ctrl+P` |
| Go to Line | `⌘L` | `Ctrl+G` (in editor) |
| Go to Symbol | `⌘⇧O` | `Ctrl+Shift+O` |
| Go to Definition | `F12` (in editor) | `F12` (in editor) |
| Rename Label | `F2` (in editor) | `F2` (in editor) |
| Send selection to assistant | `⌘⇧A` | `Ctrl+Shift+A` |
| Send assistant message | `⌘⏎` | — |
| Toggle line comment | `⌘/` | `Ctrl+/` |
| Bold / italic / emphasis / inline math (Format menu) | `⌘⇧B` / `⌘⇧I` / `⌘⇧E` / `⌘⇧M` | `Ctrl+Shift+B` / `Ctrl+Shift+I` / `Ctrl+Shift+E` / `Ctrl+Shift+M` |
| Add next occurrence | `⌘D` | `Ctrl+D` |
| Select all occurrences | `⌘⇧L` | `Ctrl+Shift+L` |
| Add / remove cursor at click | `⌥+Click` | `Alt+Click` |
| Indent / outdent selected lines | `⇥` / `⇧⇥` | `Tab` / `Shift+Tab` |
| Type tab characters instead of spaces | **Settings → Editor → Insert spaces for Tab** off | same |
| Fold all / unfold all | `⌘⌥⇧←` / `⌘⌥⇧→` | `Ctrl+Alt+Shift+Left` / `Ctrl+Alt+Shift+Right` |
| Vim mode (Normal/Insert/Visual/Visual Line, motions `hjkl`/`wbe`/`0^$`/`gg`/`G`, operators `d`/`c`/`y`, counts, `p`/`P`/`x`/`r`/`J`/`u`/`Ctrl+R`, `:w`/`:q`/`:wq`) | **Settings → Editor → Vim Mode** | same (GtkSourceView Vim) |
| Save / Save As / Save All | `⌘S` / `⌘⇧S` / `⌘⌥S` | `Ctrl+S` / `Ctrl+Shift+S` / `Ctrl+Alt+S` |
| New / Open | `⌘N` / `⌘O` | `Ctrl+N` / `Ctrl+O` |
| Close tab (the project when no tab is open) | `⌘W` | `Ctrl+W` |
| Close project | `⌘⇧W` | `Ctrl+Shift+W` |
| Next / previous tab | `⌘⇧]` / `⌘⇧[` | `Ctrl+Tab` or `Ctrl+PgDn` / `Ctrl+Shift+Tab` or `Ctrl+PgUp` |
| Reopen closed tab | `⌘⇧T` | `Ctrl+Shift+T` |
| Find | `⌘F` | `Ctrl+F` |
| Settings | — | `Ctrl+,` |
| Left Sidebar | `⌘T` | `Ctrl+T` |
| Right Sidebar | `⌘⌥P` | `Ctrl+Alt+P` |
| Bottom panel | — | `Ctrl+Shift+Y` |
| Split editor | `⌘\` | `Ctrl+\` |
| Exact equation preview | `⌥⌘E` | `Ctrl+Alt+E` |

## Delimiters

With **Settings → Editor → Auto completion** on, typing `{`, `[`, `(` or `$` inserts the closing delimiter, and `\(`, `\[` and `\{` insert `\)`, `\]` and `\}`.
A pair opens only before whitespace, the line end or a closer.
Typing the closer steps over it, and Backspace between an empty pair deletes both.
With text selected, the opener wraps the selection.
`\begin{` is left to environment completion, which adds the matching `\end{…}`.
