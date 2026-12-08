---
name: headless-codey
description: Install the Codey standalone server, start its background service, and sign in with a codeany.ai account so Codey Desktop can connect to this machine.
---

# Install and Connect Codey Server

Use this skill to install the standalone Codey server (`codey`) on Linux, macOS, or Windows, start its background service, and link the machine to the user's `codeany.ai` account.

## Supported Platforms

- Linux (`x86_64`, `aarch64`)
- macOS (`aarch64` / Apple Silicon, `x86_64`)
- Windows (`x86_64`, PowerShell)

## Step 1: Detect the OS and Existing Installation

Check the operating system and whether `codey` is already installed:

- **Linux / macOS**:
  ```sh
  uname -sm
  command -v codey || ls -l "$HOME/.local/bin/codey" 2>/dev/null
  ```
- **Windows (PowerShell)**:
  ```powershell
  $bin = Join-Path $env:LOCALAPPDATA 'Codey\bin\codey.exe'
  Test-Path $bin
  ```

If `codey` is already installed, check its version (`codey --version`) and whether the background service is running (`codey service probe`).

## Step 2: Install (or Update) the Codey Server Binary

The official installers download the latest checksum-verified release and restart any already-running service.

- **Linux / macOS**:
  ```sh
  curl -fsSL 'https://cdn.codeany.ai/scripts/headless-codeany/install.sh' | sh
  ```
  - Installs to `~/.local/bin/codey` by default (`CODEY_INSTALL_DIR` overrides the directory).
  - If `~/.local/bin` is not in `PATH`, use `"$HOME/.local/bin/codey"` directly in the following commands, and let the user know how to add it to `PATH`.

- **Windows (PowerShell)**:
  ```powershell
  & ([scriptblock]::Create((Invoke-RestMethod -ErrorAction Stop -Uri 'https://cdn.codeany.ai/scripts/headless-codeany/install.ps1')))
  ```
  - Installs to `%LOCALAPPDATA%\Codey\bin\codey.exe` by default (`CODEY_INSTALL_DIR` overrides it).

## Step 3: Start the Background Service

Ensure `codey serve` is running and stays running across logins/reboots.

- **Linux / macOS**:
  1. Run:
     ```sh
     "${HOME}/.local/bin/codey" service install
     ```
     (Or `codey service install` if `codey` is already in `PATH`.)
  2. If user `systemd` is unavailable (for example inside a container or minimal Linux host where `systemctl --user` cannot connect), start the service directly in the background:
     ```sh
     data="${CODEY_HOME:-$HOME/.codey}"
     (umask 077; mkdir -p "$data"; nohup "${HOME}/.local/bin/codey" serve </dev/null >>"$data/serve.log" 2>&1 &)
     ```
  3. Verify the service is ready (retry for a few seconds if just started):
     ```sh
     "${HOME}/.local/bin/codey" service probe
     ```

- **Windows (PowerShell)**:
  ```powershell
  $bin = Join-Path $env:LOCALAPPDATA 'Codey\bin\codey.exe'
  & $bin service install
  & $bin service probe
  ```

## Step 4: Sign In to Codey Server

`codey login` performs an interactive OAuth sign-in against your configured Codey server (`CODEY_SITE_URL` or `--server <url>`). It prints an authorization URL, tries to open a local browser, and waits for **either** a loopback callback (on a machine with a browser) **or** the user pasting the redirected URL / authorization code into stdin (on a headless remote server).

**Important for AI Agents:**
1. Do **not** run `codey login` as a blocking command without surfacing its output to the user — it will wait for OAuth completion until it times out.
2. Start `codey login` in a background process (or interactive terminal/PTY) whose stdout you can read and whose stdin you can write to:
   - Linux / macOS: `"${HOME}/.local/bin/codey" login`
   - Windows: `& (Join-Path $env:LOCALAPPDATA 'Codey\bin\codey.exe') login`
3. Check its initial output:
   - If it prints `Already signed in` and exits with code `0`, this machine is already connected! Ask the user if they want to switch accounts (`codey login --force`), otherwise skip to Step 5.
   - Otherwise, it will print a link pointing to `<server>/connect/codey?...`.
4. Send that exact URL to the user and ask them to:
   - Open the URL in their browser and sign in with the **same Codey account** used in their Codey Desktop app.
   - If they approved it in a browser on this same machine, sign-in completes automatically.
   - If this is a remote headless server without a local browser, the browser will redirect to `http://127.0.0.1:...` (which will fail to load on their local machine — that is expected). Ask the user to copy and paste that redirected URL (or the authorization code) back to you.
5. When the user sends the redirected URL or code, write it (followed by a newline) to the running `codey login` process's stdin.
6. Confirm `codey login` prints `Signed in` and exits with code `0`.

## Step 5: Verify and Report

1. Confirm the background service is healthy:
   ```sh
   codey service probe
   ```
2. Remind the user:
   - This machine will now appear under **Settings → Devices → Script connection** (and **Shared devices**) in Codey Desktop.
   - Any coding agents they want to run remotely (such as Claude Code, Codex, etc.) should be installed and signed in as this same OS user on this machine.
   - Future server updates can be triggered from Codey Desktop or by running `codey update`.
