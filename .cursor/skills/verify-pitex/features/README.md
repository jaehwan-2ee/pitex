# Pitex verification map

The window path is `gtk`. The bridge path is `drive`. Both are `helpers/verify-pitex.mjs`. The window lists pi, Claude Code, and Antigravity CLI.

| Feature | File | What a pass looks like |
| --- | --- | --- |
| Retired Codex and Grok | none | Codex and Grok run as pi providers. A stored `codex` or `grok` opens as pi: `gtk --provider stale-codex` and `gtk --provider stale-grok`. |
| Claude Code | [claude.md](claude.md) | The window lists Claude Code. The child process is missing the billing and endpoint variables the parent had. |
| Antigravity | [agy.md](agy.md) | The window lists Antigravity CLI. `drive --provider agy` proves approvals, mode `default`, the home-session import, resume, and the missing or signed-out CLI. The window command is `gtk --provider agy`. |

The fakes are the CLI stand-in. A pass here is not a pass against a vendor login.
