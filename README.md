# rustdesk-skill (`rustdesk-skill` / `rds`)

winrpc-style CLI to drive **RustDesk web** from the terminal so agents can connect to a remote PC by ID, screenshot the Flutter canvas, **OCR it into positioned text**, and click/type by text or coordinates.

> Complements (does not replace) the official `rustdesk` CLI, which is server/service-only. This is the interactive *connect-and-drive* tool.

```bash
rds c 123456789 <password> --remember-password      # connect + remember pw
rds c 123456789                                      # reconnect with saved pw
rds c 123456789 --vault secret/rustdesk/123456789     # read a Vault KV password
rds ocr --json                                       # every on-screen text + box
rds click "OK"                                        # click by text
```

- **Usage / commands**: see [SKILL.md](./SKILL.md)
- **Browser backend** uses Microsoft's [`@playwright/cli`](https://www.npmjs.com/package/@playwright/cli). `rds` looks for `playwright-cli` on PATH and falls back to `bunx @playwright/cli` or `bun x @playwright/cli`. Set `RDS_PW_BIN` to override discovery.
- **OCR** uses PP-OCRv6 Medium to recognize Japanese, English, and Chinese with one model on PaddleOCR 3.7 or later. Install the tested versions with `python -m pip install -r ocr/requirements.txt`. PaddleOCR downloads the models on first use. Set `RDS_OCR_LANG` to choose a language, or use `--lang` for an individual `ocr` or `click` command. macOS uses Vision by default.
- **Vault passwords** use the authenticated HashiCorp Vault CLI on PATH. `--vault` takes a KV path including its mount. It reads the `password` field by default. Use `--vault-field` to select another field. The Vault value is used for that connection only.
- **Session name** (required): each command scopes its browser to a named session so repeated commands reuse one tab. Set `RDS_SESSION_NAME` in `./.env.local` or inline (`RDS_SESSION_NAME=<name> rds ...`). In an interactive terminal, `rds` offers a default from your git repo/branch (falling back to the folder name), lets you edit it, and can save it to `.env.local`.
- **Connecting** waits up to 10 seconds for the password dialog, and again for the remote screen after it. Set `RDS_CONNECT_WAIT_MS` to change that (`0` looks once).
- ⚠️ **Keyboard caveat**: RustDesk web mangles shift-chars on a JP-layout remote (`@`→`2`, `+`→`=`, capitals→lowercase). For clean shell access prefer **Tailscale + SSH**; this tool is for GUI/canvas interaction. See SKILL.md.

OCR backends in `ocr/` are adapted from `pkgs/winrpc/` (PaddleOCR + macOS Vision).
