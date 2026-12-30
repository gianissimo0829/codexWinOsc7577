# Getting started with Codex CLI

For an overview of Codex CLI features, see [this documentation](https://developers.openai.com/codex/cli/features#running-in-interactive-mode).

## Restoring a Windows session in Herdr

In a kept pane, Codex can register a saved local chat with the terminal using OSC 7577. The resume command uses the native executable and the exact chat ID, even if you started Codex through npm. It preserves `--no-daemon` when you supplied it. Use the default Codex home and keep the executable outside the project and its writable directories.

Herdr Core 0.1.23 [clears the resume record](https://github.com/herdrdev/herdr-core/blob/v0.1.23/crates/herdr-core/src/resume.rs#L158-L164) if a restored program is lost again less than 10 seconds after it started. This [includes stopping the server](https://github.com/herdrdev/herdr-core/blob/v0.1.23/crates/herdr-core/src/terminals.rs#L330-L347). The pane can then reopen in PowerShell even if Codex successfully registered the chat.

For planned stops, let the restored program run for at least 10 seconds and wait for the chat to load. If you land in a shell, run `codex resume <SESSION_ID>` or use `codex resume` to pick the original chat. With several panes in the same directory, `--last` may select a different chat.
