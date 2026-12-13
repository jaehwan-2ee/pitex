# Antigravity

Settings, AI, Assistant backend, Antigravity CLI. The bridge runs `agy acp --sandbox --disable-telemetry --cli_dir_name <rel>` in the project folder with the user's own `HOME` and sign-in, pointing `--cli_dir_name` at a per-process Pitex temp folder whose `settings.json` sets `"toolPermission": "request-review"`. That leaves `~/.gemini/antigravity-cli/settings.json` untouched while routing file edits and commands through ACP `session/request_permission`.

## Sub-features

- Stream text and show `run_command` as a bash row.
- Ask before a command or file edit (`edit_file`, `write_file`, `run_command`). File edits carry unified diff hunks in `toolDetail.diff` before anything writes to disk. Approve sends `allow`, Deny sends `deny`. agy offers no `allow_always`, so Always allow sends `allow` and the bridge answers the same command or file edit again by itself until the next new or switched conversation.
- Switch the session to mode `default` (labeled `Ask before edits` when isolated settings are active) after `session/new` and `session/load`, so agy's own settings cannot leave it in `accept-edits` or `auto`. If an edit ever completes without asking outside `accept-edits`, the bridge warns once and downgrades the default mode label to `Default` (tinted orange).
- List the user's existing agy conversations for this project (ACP `session/list`) in the history list, once each, and replay one on resume.
- Abort a held turn with `session/cancel`.
- Report a missing `agy` binary, and a signed-out CLI, without exiting the bridge.

## How to get to it (user POV)

Open a `.tex` file. Press Ctrl+comma. Open the AI page. Turn on Antigravity CLI. Open the assistant and send a prompt. A command shows an approval card. The history button lists the conversations agy already has for this folder.

## Driving it with verify-pitex

```sh
node .cursor/skills/verify-pitex/helpers/verify-pitex.mjs drive --provider agy
node .cursor/skills/verify-pitex/helpers/verify-pitex.mjs gtk --provider agy
```

Pass for the agy checks means the spawned CLI received `--cli_dir_name` with `"toolPermission":"request-review"`, the CLI record has `session/set_config_option` with mode `default` and `get_state` labels `default` as `Ask before edits`, an `EDIT main.tex` prompt raises a `file` approval card carrying `+Updated title` in `toolDetail.diff` and records `"permission":"deny","tool":"edit"` on deny, the sessions folder has `agy-home-1.jsonl` titled `From the agy home` and no `agy-home-2.jsonl` (another folder), and a repeated `ALWAYS allow the build` prompt raises no approval row while the fake notes one more `"permission":"allow"`.

## Gotchas

The fake starts every session in `accept-edits` and defaults to `toolPermission: "always-proceed"` unless `--cli_dir_name` resolves to a `settings.json` setting `request-review` or `strict`. A run that skips the mode switch fails `agy-mode-default`; a run that skips `--cli_dir_name` fails `agy-isolated-settings` and `agy-edit-approval`.

Resume text is the replayed chunk `Restored`. It arrives after the `session/load` response, like the real agy.

The fake is not a login. Never point a drive at the real `~/.gemini` folder or copy anything from it.
