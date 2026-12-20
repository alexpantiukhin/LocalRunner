---
name: remove-runner
description: >-
  Use to remove a runner or a client (hub) from a broker, or to uninstall LocalRunner from this
  machine. Triggers: "remove runner", "revoke client", "uninstall localrunner", "удали раннер",
  "отзови клиента", "удали localrunner".
---

# remove-runner

Inputs: what to remove (a runner, a client, or the whole installation) and its name.

1. Read `../../shared/os/<windows|linux|macos>.md` (relative to this skill). Show what exists: `localrunner runner list` and `localrunner client list` on the broker, `localrunner status` for running jobs. Name the target back to the user and say what the removal does before running it.
2. An unmanaged runner (a GitHub Actions runner registered with `unmanaged add`, KIND `unmanaged` in `runners`) is not removed with `runner remove`: `localrunner unmanaged remove <name>` unregisters it, gives its slot back and deletes only the hook files and `.env` lines `unmanaged add` wrote; restart that Actions runner afterwards so it stops calling the hooks. A runner of the pool: `localrunner runner remove <name>` removes it from the broker and revokes its key; it asks for confirmation. The name is the one `runner list` prints; the `local:` prefix of the lists is accepted too, and a miss names the registered runners. A runner that has been offline for more than 7 days is hidden from `localrunner runners` (a last line counts it): `runners --all` lists it, and `runner remove <name>` finds it either way. A runner that has a running job: stop it first with `down-runner` (drain), or tell the user the job is lost. After the removal the machine of that runner still has its files: stop its process there (`localrunner down`) and, if it was an OS service or had autostart, `localrunner autostart off runner <name>` there.
3. A client (a hub of another machine): `localrunner client remove <name>` revokes its key; it asks for confirmation. Its waiting orders are not run. To connect a client again, a new code is needed (`up-runner`, step 3: `localrunner broker add`, then `localrunner hub join <host:port> --code-file <file>` on that machine).
4. Both commands ask `type yes`. `--yes` answers for the user: pass it only after the user has agreed to this exact removal in this conversation. A broker that is an OS service has its admin channel closed to an ordinary user: the command asks for rights itself in the user's terminal (UAC or `sudo`); ask the user first whether they are ready to confirm the prompt, name what will run and wait for the answer. An agent session has no terminal: give the printed line to the user. Never type `sudo localrunner ...` by hand.
5. Uninstall this machine: `localrunner uninstall --dry-run` first and show the plan. `localrunner uninstall` stops the runners, removes autostart, the broker service and the binary and the PATH entry; keys, history and the state directory stay. `--purge` also deletes the state directory (keys, history, logs) after confirmation and cannot be undone: never add it on your own, ask the user and say what is lost. Removing the broker OS service or the autostart entries of a service needs administrator rights: ask for readiness for the UAC or `sudo` prompt first.
6. Check the result: `localrunner runner list`, `localrunner client list`, `localrunner status`. The plugin itself is removed with the agent's own command (README, "Plugin details"), not by this skill.
