# LocalRunner

**English** | [Русский](README.ru.md)

A resource-aware job queue for a developer and their AI agents. Heavy tasks (tests, builds, lint, deploys, migrations) go into one queue and run one at a time on a suitable machine, within its memory and cores, instead of agents fighting over CPU, memory, emulators and caches. One machine or many, on one network or several. Works on Windows, Linux and macOS. One binary, `localrunner`, plays every role.

The core knows no language and no toolchain. What to run and what it needs is described by a profile in the project's own `.localrunner/profiles.toml`. The full design, formats and requirements: [`docs/architecture.en.html`](docs/architecture.en.html) ([Russian](docs/architecture.html)).

## Contents

- [How it works](#how-it-works)
- [Quick start with an AI agent](#quick-start-with-an-ai-agent)
- [Quick start by hand (one machine)](#quick-start-by-hand-one-machine)
- [Installation](#installation)
- [Updating](#updating)
- [Hub](#hub)
- [Broker](#broker)
- [Runner](#runner)
- [Several machines](#several-machines)
- [Docker Compose](#docker-compose)
- [Project profiles](#project-profiles)
- [Logging](#logging)
- [Changing settings](#changing-settings)
- [Autostart, stop, update, uninstall](#autostart-stop-update-uninstall)
- [Troubleshooting](#troubleshooting)
- [Security](#security)
- [Plugin details](#plugin-details)
- [Usage](#usage)
- [Releasing](#releasing)
- [License](#license)

## How it works

A session or an agent submits a task through the CLI. The task becomes an order and goes to the broker, which holds the queue and hands orders to runners that fit by memory, cores, programs and tags. The runner executes it and returns the result and the log. One binary plays three roles:

| Node | What it does | Where it runs | Configuration |
|---|---|---|---|
| hub | takes CLI commands, turns a profile into an order, sends it to a broker, keeps a copy of the logs, shows the dashboard | on the machine you submit from; one per OS user | `hub-policy.toml`, `logging.toml` |
| broker | holds the queue, picks a runner, keeps history and member keys | on one machine of the pool | `policy.toml`, `logging.toml` |
| runner | executes jobs, one at a time | on the machine that has the tools | `runner.toml`, `logging.toml` |

```mermaid
flowchart LR
    S[Session / agent] -->|IPC| H[hub]
    D[Dashboard 127.0.0.1] --- H
    H -->|orders, TLS or IPC| B[broker]
    B -->|assignment| R1[runner 1]
    B -->|assignment| R2[runner 2]
    R1 -->|state, log, result| B
    R2 -->|state, log, result| B
```

```mermaid
flowchart TB
    subgraph remote["zone remote: outside the networks of the broker"]
        subgraph vps["machine vps · broker · Linux"]
            vpsA["vps-a · idle"]
            vpsB["vps-b · working"]
        end
        subgraph lab["machine lab · broker · Linux"]
            labA["lab-1 · idle"]
            subgraph labC["in a container · Linux"]
                labB["lab-2 · offline"]
            end
        end
        subgraph lan["zone lan: a network of the broker"]
            subgraph office["machine office-pc · broker · Windows"]
                officeA["office-a · idle"]
                subgraph officeC["in a container · Linux"]
                    officeB["office-b · working"]
                end
            end
            subgraph shared["zone shared: one disk with the client"]
                subgraph nas["machine nas · broker · Linux"]
                    nasA["nas-runner · idle"]
                end
                subgraph local["zone local: this machine"]
                    subgraph atlas["machine atlas · hub and broker · Windows"]
                        atlasA["local-1 · working"]
                        atlasB["local-2 · idle"]
                        subgraph atlasC["in a container · Linux"]
                            atlasD["docker-1 · idle"]
                            atlasE["docker-2 · working"]
                        end
                    end
                end
            end
        end
    end
    classDef idle fill:#dff3e6,stroke:#2e9e5b,color:#1d2330
    classDef working fill:#fde8c8,stroke:#e0902b,color:#1d2330
    classDef offline fill:#eceff3,stroke:#98a2b3,color:#667085,stroke-dasharray:4 3
    class vpsA,labA,officeA,nasA,atlasB,atlasD idle
    class vpsB,officeB,atlasA,atlasE working
    class labB offline
```

The dashboard **Nodes** tab draws the same picture live: a machine is a broker, its runners split into those on the machine and those in a container, and the farther a machine is by zone from this one, the farther from the centre it stands. Names and numbers are an example.

For several machines, install the broker first, then join the hub and the runners to it (see [Several machines](#several-machines)).

## Quick start with an AI agent

The simplest way: connect the plugin and ask the agent. The plugin gives the agent skills to install, start and use the queue.

Claude Code:

```
claude plugin marketplace add alexpantiukhin/LocalRunner
claude plugin install localrunner@al-localrunner
```

Codex:

```
codex plugin marketplace add alexpantiukhin/LocalRunner
codex plugin add localrunner@al-localrunner
```

Restart the agent session, then ask in plain words:

| Say | Skill | What it does |
|---|---|---|
| "install the runner" | `install-runner` | gets the binary from a release, runs `init` and `doctor` |
| "update localrunner" | `upgrade-runner` | takes the new version from a signed release and replaces the binary with `upgrade`, restarting the roles |
| "start the runners" | `up-runner` | starts the hub, the broker and the runners |
| "run the tests through the runner" | `run` | puts the task into the queue and reads the result |
| "set up localrunner in this repository" | `repo-setup` | interviews, writes the profiles file and `temp/` in `.gitignore` after you confirm each diff, checks it with `profile check` |
| "I have suggestions for localrunner", "report a problem" | `request-improvement` | keeps what belongs to localrunner, checks open and closed issues for duplicates, groups the rest and files English issues after you confirm (a maintainer also gets the priority label; without `gh` it prints a draft and a link) |
| "show the queue" | `status-runner` | queue, jobs, runners, history, dashboard |
| "stop the runners", "turn autostart on" | `down-runner`, `autostart-runner` | stop the roles, switch autostart |
| "remove a runner", "uninstall localrunner" | `remove-runner` | removes a runner or a client from the broker and revokes its key, or uninstalls the machine (`--purge` only on your explicit word) |

The skills never raise rights on their own and never print join codes or tokens. Until the first regular release exists, use a pre-release or a source build (see below). Scopes, removal and Codex limits: [Plugin details](#plugin-details).

## Quick start by hand (one machine)

1. Install the binary. Take the script from a release, not from a branch (the repository copy holds the placeholder `@RELEASE_PUBKEY@` and refuses to install). Linux and macOS:

   ```
   curl -fsSL https://github.com/alexpantiukhin/LocalRunner/releases/latest/download/install.sh | sh -s -- --role all
   ```

   The script needs `curl` (or `wget`), `tar` and `ssh-keygen` (OpenSSH 8.1 or newer) to check the signature. A minimal image may lack them: on Debian and Ubuntu `apt-get install curl tar openssh-client`, on Alpine `apk add curl tar openssh-client`, on Fedora `dnf install curl tar openssh-clients`. The script names the package when a tool is missing.

   Windows (PowerShell, as an ordinary user; the script takes parameters only as a file):

   ```
   Invoke-WebRequest https://github.com/alexpantiukhin/LocalRunner/releases/latest/download/install.ps1 -OutFile install.ps1
   powershell -ExecutionPolicy Bypass -File .\install.ps1 --role all
   ```

   Or from source: `cargo build --release`, then `target/release/localrunner install`. The installer itself creates the configuration templates (`init`) and runs `doctor`. Details and options: [Installation](#installation).

2. Start and check:

   ```
   localrunner up        # broker, hub and runner as background processes
   localrunner status    # the queue and the pool: memory and cores
   localrunner runners   # your runner is `online`
   ```

   If `localrunner runners` prints `broker <name> unreachable since <time>`, the broker is not running or not reachable: the hub and the runners reconnect by themselves with a growing pause (1 to 30 s, no limit on attempts). `localrunner up` and `localrunner doctor` name a hub or runner that is alive but not connected to the broker.

   Runners of one pool share one budget (memory, CPU, exclusive tags), so `localrunner runners` groups them by pool: `pool default: memory 12/32 GB free, cpu 6/16 free, tags held: gradle`, above a table of its runners (NAME, STATE, KIND, VERSION, PLATFORM, MEMORY, CPU, SPEED, DISK, TAGS, READY; `--wide` adds PROGRAMS (with declared versions: `git; test-budget 0.5.0, 0.6.0`), ENFORCEMENT and CACHE; a runner that has been offline for more than 7 days is left out and counted in a last line per broker (`hidden_long_offline` in `--json`), `--all` lists it too, and `runners <name>` always shows it; `localrunner runners <name>` prints everything known about one runner: the labels of its card are the config keys (`mem_mb`, `cpu`, `disk` in MB, `max_job_timeout_s`, `min_mem_mb`, `min_free_disk_mb`, `commands`, `secrets`, `job_env`), the readiness is part of `state` (`online, idle; can start a job now: yes`), held tags are `tag held`, a row with no value is skipped, and a `jobs` row lists the jobs on the runner, running first, then the five latest finished), and the READY column says `yes`, `busy` (a job runs there) or `no` (an idle runner cannot start a job when the pool is full). `yes` only means the runner is free and the pool has at least 1 CPU and 1 MB left: reserve and quota rules, foreign load, queued orders and the size of your order are not counted, so compare your profile's `mem_mb` and `cpu` with the pool header, and use `localrunner explain` after submitting. `--json` has `pools` per broker. Read it before submitting several jobs at once. A runner whose declared `[programs]` were not found stays online (the runner reports their names; an older runner reports none): `runners <name>` prints `programs not found: ...`, `status` lists it (`runner_notes` in `--json`), and `doctor` warns for it, also for runners of other machines. A runner whose version lags behind this binary (or reports none: an earlier version) is marked the same way: its VERSION is highlighted and the note `<runner>: version 0.5.0 is behind 0.8.0: ...` follows the table (`version_behind` in `runner_notes`); at its end `upgrade` already lists the runners of other machines and containers that are still on another version, by name and version. The report reads the versions again after the roles are back and waits up to 60 s for the runners that were online at the start; for one that has not come back it says that its version could not be read again and names `localrunner runners` (it does not wait for other machines to upgrade). On a machine with a broker and no hub, `localrunner runners` and `localrunner status` ask the local broker directly, so a maintenance script can tell whether a runner is busy and with which order (`status --json`: `brokers[].running[]` with `job` and `runner`; `runners --json`: `busy` of each runner). This happens with `--broker local` while the hub does not run, and without `--broker` on a node with no hub role; on a node whose hub is stopped the bare commands still answer `the hub is not running` (exit code 1) and name both `localrunner status --broker local` (`runners --broker local`) and `localrunner up`. The caller is the owner of the broker or a `[[local_user]]` of its policy, `others_orders` hides the orders of others as through the hub, only the status and the runners are read (`history`, `log`, `status <job>` need a hub), and a running broker older than the CLI answers `restart the broker to apply the upgrade`.

   Every list and report command (`status`, `runners`, `brokers`, `history`, `stats`, `doctor`, `explain`, `runner list`, `client list`, `policy check`, `upgrade`) prints the same way: a table with a header row, a card (a label and a value per line) for one item, or a report with `ok`, `warn` and `fail` markers and a count line at the end. In a terminal the output is colored (green: fine, yellow: needs a look, red: wrong, dimmed: secondary) and a long value is shortened with `…` to the width of the window (`COLUMNS` when the terminal does not tell it). When the output is piped or redirected, or `NO_COLOR` is set, it is plain text: no colors, nothing shortened, the columns separated by two or more spaces. A version that differs from the binary's is highlighted wherever versions are shown, and `--json` does not depend on the style. A command whose output is no longer read (`localrunner up | head -2`) drops the rest of it and still finishes its work. Any other failure to write the output (a full disk under `history > runs.txt`) does not pass as success: the command finishes its work, prints `error: cannot write the output: ...` on stderr and ends with a non-zero exit code.

3. Describe a task. A profile lives in `.localrunner/profiles.toml` of a project; in any empty folder create it with:

   ```toml
   [profile.hello]
   command   = "echo hello from localrunner"   # on Windows: "cmd /c echo hello from localrunner"
   timeout_s = 60
   zones     = ["local", "shared"]
   ```

4. Run it, look at the result, stop everything:

   ```
   localrunner run hello --as me:test   # submit, show the output, return the exit code
   localrunner history                  # the runs, most recently finished first; "no runs match" when there are none
   localrunner dashboard                # starts the live page in the background, prints its link; down stops it
   localrunner down                     # the runner finishes the current job, then everything stops
   ```

## Installation

### Release scripts

Copies with the release public key built in are attached to every release (https://github.com/alexpantiukhin/LocalRunner/releases); take the script from there, not from a branch. The role is set by `--role hub|broker|runner|all` (default `all`). Other parameters: `--version X.Y.Z`, `--dir DIR`, `--offline ARCHIVE`, `--allow-elevated`, `--upgrade` (update an installed copy, see "Updating"); `--help` lists them. `latest` does not point to a pre-release: use the tag and the version, for example `.../releases/download/v0.1.0-rc1/install.sh` and `--version 0.1.0-rc1`. The script checks the signature of `SHA256SUMS` and the SHA-256 of the archive and installs nothing on any mismatch. While there is no regular release, build from source or use the pre-release link. After the installation the script runs `doctor` from the installed binary (of `--dir`, else the default directory; with `--upgrade` the one on `PATH` first), and not at all with `--dry-run`.

### From source

You need Rust; the version is set in `rust-toolchain.toml`. `cargo build --release` gives `target/release/localrunner` (`localrunner.exe` on Windows). Put it into the user's directory and prepare the node:

```
target/release/localrunner install --dry-run   # show the actions
target/release/localrunner install             # copy the binary, extend PATH, run init
```

Check the node with `localrunner doctor`. `install` starts no roles and enables no autostart. It refuses to run as root or administrator without `--allow-elevated`. Repeat the installation on every machine.

### Files of a node

| What | Windows | Linux, macOS |
|---|---|---|
| binary | `%LOCALAPPDATA%\Programs\Al.LocalRunner` | `~/.local/bin` |
| state and configuration of hub and runner | `%LOCALAPPDATA%\Al.LocalRunner` | `~/.local/share/al-localrunner` |
| state of the broker service | `%ProgramData%\Al.LocalRunner` | `/var/lib/al-localrunner` (Linux), `/Library/Application Support/Al.LocalRunner` (macOS) |

The directories can be replaced: `--state-dir` and `--config-dir`, or the variables `LOCALRUNNER_STATE_DIR` and `LOCALRUNNER_CONFIG_DIR`. `localrunner init [--role hub|broker|runner|all]` creates the state directory and the configuration templates. It never overwrites existing files. When the state directory comes from `--state-dir` or `LOCALRUNNER_STATE_DIR`, `status`, `doctor`, `up` and `down` print `state directory: <path> (from LOCALRUNNER_STATE_DIR)` (or `from --state-dir`) to stderr, so what they print to stdout does not change and a variable left set in the shell does not pass unnoticed.

To try a build of a branch against its own state, set `LOCALRUNNER_STATE_DIR` and `LOCALRUNNER_CONFIG_DIR` to new directories in that shell, run `localrunner init`, `localrunner up all`, the commands to try, and `localrunner down`, then remove the directories and unset the variables. It does not touch the usual installation, which keeps its own hub and runners.

## Updating

From the simplest to the most detailed way.

### 1. With the agent

Say to the agent: "update localrunner" (the `upgrade-runner` skill of the plugin). It shows the installed and the latest version, asks what to do with running jobs, takes the new binary only from the signed release, restarts the roles and checks the result with `localrunner doctor`. It asks before anything needs administrator rights (the broker service).

### 2. By hand: `localrunner upgrade`

Run `localrunner upgrade` from the installed binary; add `--version X.Y.Z` for a version other than the latest release. It downloads the release for this platform, checks the signature and the SHA-256 itself against the keys built into the binary, and installs nothing on any mismatch. It shows the installed and the new version, the running jobs and the waiting orders, reads the settings files with the rules of the new version (see "Settings files" below), and asks what to do: wait for the jobs, cancel them, or abort. Then it stops the roles, waits for the runners and prints how each awaited job ended (`<job>: failed, exit code 1 (profile <p>); log: localrunner log <job>`; without a profile the client label); a job still listed as running after its runner has gone keeps the hub and the broker up and nothing is replaced. It then replaces the installed binary, updates the broker service when the broker runs as one, and starts the same roles again: one stop, not two. Finish with `localrunner --version` and `localrunner doctor`. `upgrade --dry-run` also runs as root or administrator without `--allow-elevated`: it prints the plan and that the real run needs the flag.

After the binary is replaced, `upgrade` looks for the `localrunner` plugin in Claude Code and Codex (`claude plugin list --json`, `codex plugin list`) and offers to update every copy older than the binary through the CLI of that agent, each in the scope it was installed in (a project copy runs from its project; nothing is installed at user scope). Type `y` at the question `[y/N]`; `--yes` agrees, `--dry-run` only lists the copies, and without a terminal the lines print the commands to run. An agent with nothing to update gets one line with the reason (`skipped: claude is not in PATH`, `skipped: no localrunner plugin is installed`, `already current (0.34.0)`, `failed: ...`). The lines of the copies come with the summary at the end (progress is shown while they are updated); `claude plugin list` and `codex plugin list` are given up after 15 seconds, a list command of `docker` after 60 seconds and an update after 5 minutes; a stopped command is reported as failed (`no answer within 15 s`), and a failed plugin list names the commands that update the plugin by hand and the `--plugins` value that skips the agent. For Codex, when `codex plugin list` fails, `upgrade` first reads the plugin cache (`plugins/cache/<marketplace>/localrunner/<version>` under `CODEX_HOME`, by default `~/.codex`): if the highest version of every marketplace is not older than the new binary, the line is `ok    plugins in codex: already current (X, read from the plugin cache)` instead of the warning. Those commands assume the usual marketplace `al-localrunner` (for Claude Code also the user scope): check the `localrunner@` entry in `~/.claude/plugins/installed_plugins.json` or `~/.codex/config.toml` first. An agent that `--plugins` can take no copy of is not asked (`skipped (not in --plugins)`). `--plugins all|none|LIST` chooses the copies and is passed on to the downloaded binary; with `none` no command of an agent runs. An `upgrade` started by 0.33.0 or older does not pass `--plugins` on: the new binary then asks about the copies as if the flag was not given, and `--yes` agrees to the update. When you do not want that, run it without `--yes` and answer `N`. The roles `upgrade` starts again through a systemd unit or a launchd agent come back ready to take work instead of staying in drain. The summary of `upgrade` is printed once, at the very end, and its totals count the results of the plugins, of the compose files and of the broker service; a short `upgraded to X` line says earlier that the roles are back. After a refusal, a `--wait-timeout` or Ctrl+C no plugin or compose update is offered.

On a machine without a working binary, take the release script instead (`install.sh --upgrade` or `install.ps1 --upgrade`, see "Release scripts"): it fetches the binary and runs the same `upgrade`.

### 3. Details and parameters

- **Short plan.** The plan is short lines that follow the flags: `running jobs: N (the upgrade waits for them)` with `--yes` (with `--cancel`: cancels them; with neither: `you choose: wait for them or cancel them`) with the jobs and the flags that change this, `waiting orders: N (stay queued)` with their ids, and for a broker service `broker service: updated while the roles are stopped` with what it needs (no `you are asked` line with `--yes`; with `--no-elevate` the single line ``broker service: not updated; run `localrunner broker update-service` yourself``). Every progress line names the step it is in.
- **Orders held by the hub.** The plan names every running job of another runner that `upgrade` does not stop and says what stopping the hub does to it: nothing is cancelled, the job keeps running at its broker, a `run` or `submit --wait` on it ends with exit 3 (a `wait` only when the hub is away for more than 60 s), and `localrunner wait <job>` reads its result once the hub is back. The hub that starts under an upgrade detaches every order it holds, running and waiting, whether or not its sending process still lives, so none is cancelled as `sender_gone` later. This includes an order of `submit --no-detach`: after an upgrade cancel it with `localrunner cancel <job> --as <label>` when it is not needed. A `down hub` and a later start detach nothing. On a node without a hub the running jobs are read from the runners of the machine (the waiting orders are not known then); each job is listed with its profile (without one the client label) and running time when the runner knows them (`<job> on local:<runner> (<profile>), running 5m00s`). A restarted runner has 60 s to reconnect before `upgrade` reports it as missing; on a node without a hub each restarted runner is asked over its own control channel for its link to the broker and its version. A download that GitHub refuses for its rate limit says so with the time the limit resets, and names `--version X.Y.Z` and `--offline ARCHIVE` as ways around it. The download shows the percent, the rate and the time left: one line rewritten in place on a terminal, separate lines in a log.
- **Without a terminal** (a script, an agent, CI): `--yes` skips the question and waits for running jobs; `--yes --cancel` cancels them; `--dry-run` only shows the plan; `--wait-timeout 15m` ends the wait with nothing replaced; `--offline ARCHIVE` takes the files from a folder instead of the network. Ctrl+C while waiting replaces nothing.
- **A runner list that could not be read.** When a broker does not answer while `upgrade` collects the running jobs, `upgrade` does not take the empty list for "no jobs": the message names the broker and the reason and says that the runners it stopped start again, and when it does go on, a `warn` line names each broker it could not read.
- **A slow or cut download.** The archive is fetched without a total time limit: a connection that gives no byte for 60 seconds is dropped, and the download goes on from the byte it reached (up to 5 times); an error names `gh release download` and `upgrade --offline ARCHIVE` as the way around.
- **A runner that did not come back.** After the restart `upgrade` reads the pool again; a runner it could not check (the broker did not answer; without a hub, the runner's control channel did not answer or cannot be accessed by this user, as that of a runner service that runs as another account) is reported as `not known whether it reconnected`, not as one that did not reconnect. A channel that refuses access is reported at once with the reason, without the 60 s wait; the runners are asked side by side, so a hung one does not hide the others, and their secrets without a value are named as on a node with a hub.
- **Job hooks of unmanaged runners.** After the restart `upgrade` compares the hook scripts `unmanaged add` generated for the GitHub Actions runners of this machine with what the new version writes, and writes the outdated ones again with the settings they carry (`--max-wait`, `--state-dir`, `--config-dir`; a `job-started` hook without `--max-wait` gets `3600s`); the TTL and the label live in the registration and do not change, and the Actions runner needs no restart. The registrations are read from the pool of the hub, without it from `broker.db` for reading only; when neither can be read, one line says so and points to `doctor` (without a running hub: `doctor` run as an administrator, `localrunner doctor --elevate`; `doctor` then reads `broker.db` itself, of the broker service when the broker is one, and checks the hook scripts). An installation without a role has nothing to check and gets no such line. A script is left alone and the full `unmanaged add` command is printed when it calls another binary, was edited by hand or is not generated, is missing, or cannot be read or written (the files belong to another OS user). None of this changes the exit code. `upgrade` also sets up the helper that freezes idle Actions runners for the registrations of this OS user (see "Load outside the broker"), also when the binary is already current. Hooks that call the copy of another OS user are the next point.
- **A runner service that runs another binary.** `upgrade` reads the program of each runner OS service. A service that starts a binary the upgrade does not replace is not drained, stopped or restarted; the summary says `runner <name>: OS service <service> runs <path>, which this upgrade does not replace: it keeps the old version until <path> is updated by ...` (`localrunner broker update-service` for the copy of the broker service, otherwise whatever installed the service), and `upgrade` exits 2. A service whose program cannot be read is handled as before.
- **The source of the new binary.** `upgrade` installs the file it runs from, whatever its name (`localrunnerw.exe` is still taken from beside it). When a source file is missing it says `upgrade cannot replace <target>: <source> does not exist; nothing was stopped`.
- **Binaries of other OS users.** The job hooks of an unmanaged runner that works as another OS user call that user's copy of `localrunner`. `upgrade` finds every other binary the hooks of this machine call, lists it in the plan with its owner and version, and with administrator rights brings it to the new version: it puts the binary it has just installed in place of that file, running as its owner (`sudo -u <owner>`), so the owner, the group and the mode stay, and writes the outdated hooks again as that user. The rights belong to the same single question (`--yes` agrees to it), and each version is read as the owner, never as root; a file that does not report a version of `localrunner` is not replaced; without the rights the version is known only when the file is the same as the old or the new binary of this installation. Hooks this user cannot read, and the `broker.db` of a broker service when no hub tells the registrations, are read in the same step. Roles that run from such a copy are named and not restarted. After a no, `--no-elevate`, a refused `sudo`, or without a terminal and without `--yes`, each copy left behind gets one warning with its path, its version and the command that updates it, the first line of the result is not `ok`, and the exit code is 2. When a part of the node cannot be checked, `upgrade` says that the node may be updated only partly (exit code 2 when the broker is an OS service). A copy that belongs neither to you nor to the user of the runner (`/usr/local/bin/localrunner` of root), and your own copy in another directory, are never replaced: the warning names the command, and the exit code is 2. The check also runs when the binary is already up to date. On Windows such a copy is only named, because nothing runs there as another user without a password. `doctor` accepts hooks that call such a copy of the same version; for an older copy, or one whose version it cannot read, it prints what to run.
- **Roles that have a unit.** A hub or runner registered with `autostart on` is started again through its service manager (Linux: the systemd user unit, `systemctl --user start`, with its `EnvironmentFile`; macOS: the launchd agent, `launchctl start`); other roles start as detached processes of the shell that ran `upgrade`, and an `env:` secret that only your shell had is lost. After the restart `upgrade` names every secret of a restarted runner that reports no value and is not kept in the keychain (names only; before the restart nothing is claimed), a runner warns at start about every secret whose `env:` variable is unset or whose `file:` is missing, and `doctor` reports the same (names only, never values). Prefer `file:` sources: `localrunner secret set <runner> <NAME>` reads the value from standard input (or `--value-file`), keeps it in a private file of the state directory and points `[secret.NAME]` at it; `secret list` shows what each runner reports about its secrets (source kind and whether it gives a value), `secret remove` takes the secret and its file away.
- **One administrator request.** With the broker as an OS service, `upgrade` names the step in its plan, asks one question about administrator rights before anything is stopped (it lists every elevated step: this one, the restart of runner OS services and the update of the binaries of other OS users; a no runs none of them and leaves the commands to you), and runs `broker update-service` from the new binary while the roles are stopped, before it starts them again; the one prompt of the OS (UAC or `sudo`) follows that question at once, on every OS and before anything is stopped, so nobody has to stay at the screen until the jobs end. It starts a helper process with the rights, from the new binary, which waits and runs exactly the steps of the question, each once, when `upgrade` tells it to; when the upgrade is given up (Ctrl+C, `--wait-timeout`, a failed replacement), when its `upgrade` process ends, or when the new binary is no longer the file the rights were given for, the helper changes nothing. A step asks for the rights itself, as `broker update-service` does, where `sudo` cannot start the helper without a password and there is no terminal, when the binary is already current, and when runner services are started again after an upgrade that was given up; `--yes` agrees to it, also without a terminal, and `--no-elevate` leaves the printed line to you. The prompt waits up to 300 s for an answer; when it is refused or not answered, `upgrade` says so at once and goes on without the steps that need the rights: the broker service stays old, the runner services keep running the old version, the exit code is 2, and a later answer changes nothing. An update that has begun is waited for up to 900 s more. When the wait for the jobs ended early or the binary was not replaced, the service is not touched. When the binary is already current and only the service is old, `upgrade` offers the service update alone. The step that starts runner services again ends within 5 minutes and names the command to run by hand. A service that already runs the version ends with `already current`; a service newer than the binary is not replaced; a failed copy starts the stopped service again and says so. When the service is still on the old binary after that step (the rights prompt was declined or could not be shown, or the copy failed), `upgrade` exits 2 and its last line is not `ok`, so a script does not take the update for done.
- **Over a non-interactive `ssh host cmd`** `~/.local/bin` is not in the `PATH`: call `~/.local/bin/localrunner`.
- **Broker as an OS service** keeps its own copy of the binary, and `upgrade` updates it in the same stop, before the roles start again, with `localrunner broker update-service`; run that command from the new binary any time (`--dry-run` shows the plan). When the major protocol version changed, a command that meets the service still on the old one (`status`, `submit`, `reload`) says `refused: protocol 2.0 is not supported; the role answers on protocol 1.0, ...` and names this command, `down` says the role runs on the old protocol instead of `not running`, `upgrade` says in its plan that it updates the service while the roles are stopped, and the release notes carry an automatic **Breaking** line.
- **Service binary and limits.** On Linux and macOS the binary of the broker service and its directory belong to root (mode 0755): `broker install-service` and `update-service` set that, also when the version is already current, and `doctor` warns (`broker service binary`) when another user can replace them. Services and autostart entries give jobs a soft limit of at least 4096 open files; `update-service`, `runner restart-service` and `upgrade` raise it in installed service definitions and never lower it, and `upgrade` also in the autostart entries (a systemd user unit, a LaunchAgent) of an older version: a role it restarts gets the limit at once, any other entry from its next start. A service that may run jobs is not restarted for the limit alone: the command to run is printed. On macOS a service that launchd has not yet let go is loaded again for up to a minute; if it still does not load, `upgrade` puts it in the summary with the start command and exits 2.
- **Runners of other machines.** Before it stops anything, `upgrade` names the joined runners that the new broker will refuse (see "Local and joined runners").
- **Several machines:** one by one, the broker first; all in the same window when the major protocol version changes. `localrunner runners` marks a runner whose version differs from the binary.
- **Docker runners:** change the image tag, `docker compose pull`, `docker compose up -d` (see "Docker Compose").
- **Plugin** (skills for the agent) is updated separately: `claude plugin marketplace update al-localrunner`, then `claude plugin update localrunner@al-localrunner --scope <scope>`, then restart Claude Code.
- **Settings files.** Before it stops anything, also with `--dry-run`, `upgrade` reads `hub-policy.toml`, `policy.toml`, `logging.toml` and the `runner.toml` of each runner of this installation with the rules of the new version. A file the new version refuses is named with its full path and the reason, and nothing is stopped or replaced (exit code 1). The files of the broker service are checked when this user can read them, else one line says `not checked`; an update of that service alone checks them too. After the wait for the jobs every file is read again: one that is refused by then, or a hub policy that needs another rewrite than the one shown, ends the upgrade with nothing replaced, and the old roles start again, with the dashboard if it ran. A hub policy moved to stages by hand meanwhile is kept as it is, and the upgrade goes on.
- **From 0.34.0 or older to 0.35.0 and newer:** a `hub-policy.toml` with `strategy`, `broker_zone_order`, `balance_metric` or `balance_window` must move to stages, or the hub does not start. `upgrade` shows the diff and asks to write it (see "Upgrade from 0.34.0" in [Hub](#hub)).
- Database schemas are upgraded at start with a backup; rolling back to an older version is not supported.
- All details: "Autostart, stop, update, uninstall".

## Hub

Needed on every machine you submit runs from. One hub per OS user.

Install and start:

```
localrunner install --role hub   # the binary and the hub templates (init)
localrunner up hub               # or: localrunner hub run (in the foreground)
```

If the broker is on another machine, the hub joins the pool (the broker issues the code, see [Broker](#broker)):

```
localrunner hub join <host:port> --code-file code.txt --name office
localrunner brokers         # check: the broker is listed, its zone, availability, version
```

The code can be passed as `--code-file file`, `--code-file -` (standard input), the variable `LOCALRUNNER_JOIN_CODE`, or a command-line argument. The last way shows the code to other users of the machine.

A running hub does not know a broker joined after it started until it is told: `localrunner reload hub` rereads the policy and connects the new brokers without a restart (a stopped hub connects them when it starts). After `hub join`, the runners of the new broker answer orders by their requirements, not by their names: address a particular machine with what it declares (`platforms`, `tags`, `programs` in the profile, a `zone`/`zones` filter, or a `[profile.X.variant.NAME]` with `when = { runner = [...] }`), and check what the hub sees with `localrunner runners` (the ZONE column) and `localrunner explain <job>`, which says for a waiting order why each other runner does not suit it.

Configuration: `hub-policy.toml` in the configuration directory. It decides which broker gets an order:

```toml
[brokers]
order           = ["win-host", "linux-box"]     # names from hub join; decides after the stages
query_timeout_s = 3
query_attempts  = 3
zone_query      = "sequential"                  # sequential | all
query_retry_s   = 5

[[brokers.stage]]                               # how brokers are compared, one stage after another
by    = "zone"
order = ["remote+lan", "local"]                 # zones may share a step

[[brokers.stage]]
by      = "resources"                           # what the order leaves free
prefer  = "smallest"                            # smallest | largest
measure = "memory"                              # memory | cpu | fill | runners
step    = 4096                                  # optional: values in one bucket of 4096 MB are equal

[[brokers.stage]]
by     = "load"
metric = "busy"                                 # jobs | busy | runs | fill
window = "24h"                                  # optional, 1m to 365d

[[brokers.rule]]                                # the first rule that matches the order wins
name  = "heavy"
when  = { mem_mb = { ge = 16384 } }
order = ["linux-box"]                           # order, stage or both
stage = [{ by = "load", metric = "jobs" }]

[outbox]
ttl_hours = 24                                  # how long an order waits for a broker
on_expire = "fail"                              # fail | keep
```

Without the file the defaults apply. The zones a profile may run in are named by the profile itself (`zone` / `zones`, required, see the fields table below). An order limited to the zone `local` (`zones = ["local"]` in the profile or `--zones local`) goes only to a broker on that machine. On the broker's machine the hub does not join by code: the broker lets local users in by the `[[local_user]]` list in `policy.toml` (`install` adds you). Commands for working with jobs: see [Usage](#usage).

**Which broker gets the order.** A broker that would start the order now is always preferred to one where it would wait: no stage makes an order wait for a preferred broker while another one is free. Orders placed together choose their brokers one after another: the hub asks the brokers about the next order only after the previous one was sent, so a runner the previous one took no longer counts as free. An order that pauses between its query attempts does not hold up the others. A connected broker that does not answer within `query_timeout_s` holds up only one order: the next ones do not wait for it until it answers, reconnects, or ten query timeouts pass. The rest is one mechanism, the list of stages `[[brokers.stage]]`: brokers equal on a stage go to the next one, and after the last stage `order` decides. Each stage compares one thing, named by `by`:

| `by` | Compares | Keys |
|---|---|---|
| `zone` | the zone of the broker | `order`: every zone once, the most preferred first; `"remote+lan"` puts two zones on one step. Without this stage the zones have no priority. At most one per list |
| `resources` | what the order leaves free on the runner it would get | `prefer`: `smallest` (pack tightly) or `largest`; `measure`: `memory` (MB), `cpu` (cores), `fill` (the smaller free share of memory and CPU) or `runners` (how many runners of the broker suit the order) |
| `load` | the load of the broker, the lowest first | `metric`: `jobs` (in work now: the running jobs the broker reports plus the orders of this hub placed there and not finished), or over `window` (`30m`, `6h`, `7d`; from 1 minute to 365 days, 24h when omitted) `busy` (busy time of the runners), `runs` (the number of runs), `fill` (the larger of the memory and the CPU share of the pool) |

`step` of a `resources` or `load` stage is optional: values in one bucket of that size are equal, so the next stage decides. It is in the unit of the figure: MB, cores, percent, runners, jobs or runs; for `busy` it is a period such as `"10m"`. A list may use at most 8 different windows; more is an error. A broker that reports no value for a stage (an earlier version) comes last on it. Without stages the list is one zone stage `["local", "lan", "remote"]`; an explicit empty list (`stage = []`) leaves only `order`. The queued orders of another hub are not seen, so two hubs that send at the same moment may choose the same idle broker.

The zone and resources stages (except `runners`) also order the suitable runners inside the chosen broker, after its own `runner_order` (see [Broker](#broker)); without them the broker orders its runners by its own policy. This needs 0.35.0 on the broker.

For example, "remote first, then lan, then local; inside a zone the tightest fit; then the least busy" is the three stages `zone` with `["remote", "lan", "local"]`, `resources` with `smallest` `memory`, and `load` with `busy`.

A `[[brokers.rule]]` sets `order`, `stage` or both for the orders its `when` matches; its `stage` replaces the whole list, what it leaves out comes from `[brokers]`, and a rule without `when` matches every order. The conditions are those of `[[rule]]` of the broker (see [Broker](#broker)) without `client_label`, `client_key` and `machine_id`, which only a broker knows. Neither a rule nor a stage widens the zones an order allows. `localrunner explain <job> --verbose` and `localrunner status <job>` show the stages and the figures compared (kept in the memory of the hub, so they are gone after a hub restart):

```
routing: rule `heavy`
  stages: zone remote+lan > local; load jobs; load fill over 24h; then the configured order
  1. linux-box: zone lan; in work 0; fill 12%
  2. win-host: zone lan; in work 1; fill 40%, history 3600s of 86400s
```

Commands (each shows the diff, writes a backup and reloads the hub; `--dry-run` writes nothing; `--rule NAME` works on the stages of a rule, `--rule-number N` on those of the rule at that place, for a rule without a name; places are counted from 1). While the list has no stages of its own, `add-broker-stage` starts from the default one, so a `load` stage comes after the zones; `set-broker-stages` replaces the whole list:

```
localrunner policy add-broker-stage --by zone --order remote,lan,local
localrunner policy add-broker-stage --by resources --prefer smallest --measure memory --step 4096
localrunner policy add-broker-stage --by load --metric busy --window 6h --at 2
localrunner policy change-broker-stage 2 --window 24h
localrunner policy move-broker-stage 3 1
localrunner policy remove-broker-stage 2
localrunner policy set-broker-stages "[{ by = 'load', metric = 'jobs' }]"      # the whole list of [brokers]
localrunner policy set-broker-stages --rule heavy "[{ by = 'load', metric = 'runs' }]"   # the whole list of a rule
localrunner policy add-broker-rule heavy --when '{ mem_mb = { ge = 16384 } }' --order linux-box --stages "[{ by = 'load', metric = 'jobs' }]"
localrunner policy remove-broker-rule heavy
localrunner config unset hub brokers.stage      # back to the default
```

**Upgrade from 0.34.0.** The keys `strategy`, `broker_zone_order`, `balance_metric` and `balance_window` are gone, in `[brokers]` and in the rules. A `hub-policy.toml` that still has them is refused: the hub does not start with it, and the error names the keys, shows the stages that do the same and prints the `localrunner policy set-broker-stages ...` command that puts them in the file. `localrunner upgrade` does it itself: it shows the diff of the file and asks (`--yes` agrees, `--dry-run` only shows it; on a no nothing is stopped or replaced), and writes the file after the binary has been replaced and before any role starts, so the old hub never reads it. Comments, line endings and the other keys stay, and the old file is kept beside it as `hub-policy.toml.bak-<time>`. When the replacement of the binary fails, the file is not touched; a file changed by hand while `upgrade` waited for the jobs is left alone, and nothing is replaced if it still has the removed keys. When the file cannot be written after the replacement, `upgrade` names it, prints the `set-broker-stages` command for the file as it is then (no ready command when the file cannot be read or parsed) and ends with exit code 1; an `upgrade` killed between the two steps leaves the new binary with the old file, and the hub prints the same command when it starts.

## Broker

One per pool. Holds the queue, member keys and history. Executes nothing itself.

Start on a user's machine:

```
localrunner install --role broker
localrunner up broker       # or: localrunner broker run
```

Start as an OS service (a dedicated machine, several users). Administrator rights are needed. The service runs under its own account, never root or SYSTEM:

```
localrunner broker install-service --dry-run
localrunner broker install-service
```

To check the firewall before the broker starts, install without starting: `localrunner broker install-service --no-start` registers and enables the service (it starts at boot) and leaves it stopped; `localrunner broker start-service` starts it (administrator rights are needed for both).

Remove the service with `localrunner autostart off broker` or `uninstall`. `down` does not stop the service: use the OS service manager. Without administrator rights `down broker` names the running service and prints the command that restarts it from an elevated shell (exit code 1). `up` does not start it. Configuration: `policy.toml` in the broker's state directory. Without the file the defaults apply. Main tables:

| Table | Purpose |
|---|---|
| `[listen]` | the address the broker listens on. Without it the network is not listened to. Wildcard addresses (`0.0.0.0`, `::`) are rejected. In a container: `address = "container"` |
| `[networks]` | named networks; the hub's zone (`lan` or `remote`) depends on them |
| `[[shared]]` | `members = ["main-laptop", "docker-1"]`: client labels and runner names that reach one shared disk; the zone between them is `shared`. The label of a client is unique: `broker add --label` refuses a taken one. Applied on reload |
| `[[remote_runner]]` | `name`: a runner of another machine that may work with this broker (see "Local and joined runners"); managed by `localrunner policy allow-remote-runner\|remove-remote-runner <runner>` |
| `[[local_user]]` | who may use local IPC: `name`, `label` |
| `[queue]` | `strategy` = `priority-fifo`, `fair-share`, `weighted` |
| `[[rule]]` | priority, reserve, quota, weight by the `when` condition (the first matching rule for each field) |
| `[routing]`, `[[routing.rule]]` | which of the suitable runners gets an order first: `runner_order` (names), `runner_zone_order`; a rule sets `runner_order` for the orders its `when` matches |
| `[pool]` | `name` (shown by `localrunner runners`, default `default`), `mem_mb`, `cpu`, `exclusive_tags`; by default all memory and cores of the broker machine |
| `[limits]` | `max_job_timeout_s`, `timeout_above_max` (`reject` or `trim`), `job_log_max_mb`, `max_active_per_client`, `api_requests_per_min` (1200) |
| `[resources]` | limits of a job by its declared `mem_mb` and `disk_mb`: `mode` = `off`, `warn` (default), `limit`, `kill`; `mem_headroom`, `disk_headroom` (factor, default 1.25). See [Resource limits](#resource-limits-cleanup-and-foreign-load) |
| `[admission]` | `foreign_load` = `off` (default) or `wait`: wait while foreign processes load the runner machine; `mem_headroom_mb` (256) |
| `[commands]` | `default = "any"` or `"named"`; `[[commands.client]]` for single keys or labels |
| `[visibility]` | `others_orders` = `none`, `summary`, `full`: what other clients see |
| `[cancel]` | `others = "none"` or `"owner"`: who cancels other clients' orders |
| `[join]` | `code_ttl_min`: lifetime of a join code (60) |
| `[orphans]`, `[grace]`, `[results]` | what to do with orders of a vanished hub, the grace period for a lost runner (`lost_min`), result retention |
| `[history]`, `[saturation]`, `[cache]`, `[services]` | history retention, saturation thresholds, shared cache, runner services |
| `[[secrets.allow]]` | which label may ask for which secrets |

Example:

```toml
[listen]
address = "192.168.1.10:7443"

[[local_user]]
name  = "alex"
label = ""

[[rule]]
name     = "ci-first"
when     = { client_label = "ci" }
priority = 100

[[rule]]
name     = "nightly"
when     = { client_label = { in = ["ci", "night"] }, project = { glob = "lr-*" }, mem_mb = { ge = 8192 }, not = { tag = "flaky" } }
priority = 50
```

A condition value is a plain value (equality) or a table of tests: `in`, `prefix`, `glob`, `ne` for strings and `lt`, `le`, `gt`, `ge` for numbers, plus `any = [...]` and `not = {...}`. Rules with a condition on declared attributes (`source`, `project`, `profile`, `tag`, `label`, `submitter_label`, `platform`, `mem_mb`, `cpu`, `disk_mb`, `timeout_s`, `min_mem_mb`) are allowed only together with a positive `client_label` condition. A negative `priority` is allowed. There is no aging: under a constant stream of higher-priority orders a low-priority order can wait indefinitely; `[queue] age_after_min` from older files is ignored with a warning. Unknown tables and keys are rejected with a line number.

**Which runner gets the order.** Among the runners that fit and are free the broker takes the first by `[routing] runner_order` (names; a runner that is not named comes after the named ones), then by the zone and resources stages the hub sent with the order (see [Hub](#hub)), then the nearest zone, then the one with the most free memory. A `[[routing.rule]]` gives its own `runner_order` to the orders its `when` matches; the first matching rule replaces the default list, and no `client_label` is required in it. It is a preference and not a reservation: when the named runner is busy, a free one takes the order. `explain` names what decided (`` runner order: runner rule `big-box` ``). `policy check` lists these rules (``runner rule 1 big-box: when ...; runner_order [...]``) and does not check the names of runners.

```toml
[routing]
runner_order = ["box-1", "box-2"]

[[routing.rule]]
name         = "big-box"
when         = { profile = "rust-unit" }
runner_order = ["box-big"]
```

Commands:

```
localrunner policy check [file]   # check without applying
localrunner policy reload         # apply every table, [listen], [networks] and [[shared]] included; only on the broker machine
localrunner logging reload        # reread logging.toml in every running role
```

Joining members:

```
localrunner broker add --name office --label dev              # for a hub: prints the address, the code and the certificate fingerprint
localrunner broker add --runners 2 --address 192.168.1.10:7443  # for runners: a code for 2 joins
localrunner broker add --runners 1 --code-file code.txt         # write the code to a new file instead of printing it
localrunner runner list
localrunner runner remove <name> [--yes]   # remove a runner and revoke its key
localrunner client list
localrunner client remove <name> [--yes]   # revoke a hub's key
```

`broker add` uses the broker's admin channel: on a broker installed as a Windows service it needs an administrator, on Unix the OS user of the broker. `runner join` and `hub join` refuse to run as an administrator, so the code has to cross between two users: run `broker add --code-file <file>` as the administrator (the file must not exist yet), then `runner join <address> --code-file <file>` as the regular user, and delete the file. The code never appears on the screen; the address, the fingerprint and the expiry are printed as usual. On Unix, when the broker is an OS service and the OS refuses the channel, `broker add`, `policy check`, `policy reload`, `runner list|remove` and `client list|remove` ask and re-run themselves as `sudo -u al-localrunner /usr/local/libexec/al-localrunner/localrunner <command>` (the service account with the service's own binary); without a terminal or with `--no-elevate` they print exactly that line.

A code is valid for 1 hour and for the given number of joins. The address with the port must be reachable by the member. The certificate fingerprint is part of the code, so there is nothing to compare by hand. `runner remove` and `client remove` ask for confirmation; without a terminal (scripts, agents) they need `--yes`. `runner remove` takes the name as `runner list` prints it, and also with the `local:` prefix that `status` and the dashboard show; a name that is not registered is refused with the list of the registered ones.

Load outside the broker: unmanaged runners and slots. Jobs of a third-party runner, first of all the GitHub Actions self-hosted runner that `install-runner` registers on the same machine, run outside the broker, so the broker would start its own orders on top of them. Register that runner with the broker as an unmanaged runner, and its workflow jobs wait for a slot of the pool first:

```
localrunner unmanaged add <name> --kind actions --dir <runner-dir> [--ttl 6h] [--max-wait 15m] [--label <label>] [--freeze | --no-freeze]
localrunner unmanaged remove <name>
localrunner unmanaged helper on|off [--user NAME]
localrunner slot acquire <name> --log <file> [--max-wait 15m]
localrunner slot release <name> --log <file>
```

`unmanaged add` registers the runner in `broker.db` (`--ttl` is how long a held slot lives without `slot release`; `--max-wait` is written into the `job-started` hook as the `--max-wait` of `slot acquire`, so no hand edit of the hook is needed; without it the hook is written with `--max-wait 1h`; the wait counts against the `timeout-minutes` of the workflow job, so set that limit with a margin above it and catch a hung step with `timeout-minutes` of the step), writes `<runner-dir>/hooks/job-started.sh|ps1` and `job-completed.sh|ps1` and the two lines `ACTIONS_RUNNER_HOOK_JOB_STARTED` and `ACTIONS_RUNNER_HOOK_JOB_COMPLETED` of `<runner-dir>/.env` (every other byte of the file stays, a hook file it did not write is never overwritten), and does not restart the runner: restart it so it reads `.env`. `unmanaged remove` unregisters the runner, gives its slot back and deletes only what `add` wrote. `unmanaged remove` deletes an `.env` line only when its value is the path of a hook file `add` wrote, and names every other line of those variables that it leaves. `unmanaged add` refuses, before it registers or writes anything, a directory whose hook files carry the marker of another runner (one Actions runner directory serves one registration; remove the other first) and a name that is registered for another `--dir` (run `unmanaged remove <name>` first; the same directory again is a safe repeat that keeps the record of the last hook). When a step fails after the registration changed, the error prints the directory and the steps to finish by hand. The hooks call `slot acquire` before a job and `slot release` after it; run them by hand only to test. `--kind` is `actions` (the default and the only kind); `--dir` is the directory of the Actions runner and is required for it; `--ttl` (`90s`, `15m`, `2h`, default `6h`) is how long a held slot lives without `slot release`. `--label <label>` sets the client label the slots of this runner are planned with, so a `[[rule]]` with `when = { client_label = "<label>" }` gives the slots of self-hosted runners a priority apart from the orders of the OS user that runs the hooks (the label is free text and needs no `[[local_user]]` entry; without it the slots carry the label of that user); `localrunner unmanaged label <name> [<label>]` sets or clears it later (a waiting slot is planned again at once, a held slot keeps what it was granted), `runners <name>` shows it as `label`. A slot has no secrets, so `[[secrets.allow]]` does not apply to it. A repeated `unmanaged add` without `--label` keeps the label the registration has; only `unmanaged label <name>` without a label clears it. The registered runner is listed by `runners`, `status` and `doctor` and in the Nodes tab of the dashboard as KIND `unmanaged`, with the state `idle`, `waiting`, `holds the pool` or `unknown` (no hook has reached the broker yet); `runners <name>` prints its card (kind, directory, ttl, slot, hooks seen, last hook). `doctor` warns when no hook has reached the broker, when a hook file or an `.env` line is missing, when a hook file differs from what this version writes, calls another binary, was edited by hand or cannot be read (each warning names the full `unmanaged add` command that fixes it, with the `--ttl` of the registration and the `--max-wait` and directory flags of the hook) and when the hook log `<runner-dir>/localrunner-hook.log` wrote a failure in the last 24 hours (the lines of a job that only waits for the pool, or whose wait a `slot release` ended, do not count). The hook log is read for its oldest failure of the last 24 hours (the cause), which the warning quotes; `unmanaged remove` keeps `localrunner-hook.log`, so `doctor` can warn about its lines again for 24 hours after the runner is registered again; when a broker is unreachable, `doctor` names the unmanaged runners registered at it, read from the `broker.db` of this machine when it has one (a `broker.db` that cannot be read is reported as that, not as a missing one), instead of staying silent. The `unmanaged add` commands run as printed: they name the binary by its full path; when the hook files belong to another OS user they start with `sudo -u <user> -H`, and unless that user can certainly run this binary (mode bits, without looking up groups or access lists) they name the user's own copy, which must be updated first. With administrator rights on a node with a broker service, `doctor` also reads the registrations of the service when the installation has no role or a broker of its own beside the service, or the hub lists no broker of this node, and when there is nothing to check one line says why. `runners --json` reports the state `unknown` as the table does. When `unmanaged add` is given `--state-dir` or `--config-dir`, the hook scripts carry the same flags before `slot` (paths made absolute and quoted for the shell), so they talk to the broker the runner was registered in; without flags and without `LOCALRUNNER_STATE_DIR` set (or when it equals the default), the scripts contain no flags and use the default state directory. When `--state-dir` is not given but `LOCALRUNNER_STATE_DIR` set the state directory, `unmanaged add` writes that resolved directory as `--state-dir` into the hook scripts too (unless it is the default one), because the environment of the Actions runner is not that of the shell. The dashboard needs a running hub; the hooks need only the broker, and so do `runners` and `status` on a machine without a hub; after a broker restart the hub reconnects within about 20 seconds.

**An idle Actions runner is frozen while another one holds the slot.** GitHub gives a job to any idle runner, also to one whose machine is busy, and that job then waits in its hook although another machine is free. So while a job of one runner holds the slot of the pool, a helper stops (`SIGSTOP` on Linux and macOS, a suspended process on Windows) the `Runner.Listener` of every other idle Actions runner of this machine: GitHub gives it no job then, and it runs again as soon as the slot is free. A runner with a job, also one whose job waits for the slot, is never stopped: the helper looks for `Runner.Worker` and reads the log of the listener before and after it stops it, and leaves alone a runner whose log it does not understand. The helper is this binary, runs as the OS user of the runners without administrator rights and starts at login (a scheduler task, a systemd user unit or a LaunchAgent named `freezer`), and the OS starts it again whenever it dies, however often (within seconds on Linux and macOS, within a minute on Windows), so a listener it left frozen is let go; the broker only tells it who must not take work and gets no extra rights. `unmanaged add` sets it up and starts it, `upgrade` does so for the runners registered earlier, and `unmanaged remove` of the last runner it serves and `uninstall` remove it. `unmanaged helper on` sets it up by hand (after a failure, and as the other OS user when the runner belongs to one: each OS user needs its own helper), `unmanaged helper off` stops and removes it until the next `unmanaged add` or `upgrade`. `unmanaged add ... --no-freeze` leaves one runner alone for good, also after a repeated `add` without the flag, and `--freeze` undoes it. A runner in a container is registered as not freezable, since no helper can run there; one registered before 0.41.0 is marked so when it is registered again inside its container. Everything frozen runs again when the slot is released or lapses, when the registration is removed, when the helper starts or stops, and when the broker goes away or falls silent. The helper writes `unmanaged/frozen.json` of the state directory before it stops a process, so the next start lets go what a killed helper left; a listener left frozen for nine minutes or longer is let go only when its log says that it is idle, and is ended otherwise (its service starts it again), because GitHub may have given its job to another runner by then. `runners` and `status` show the state `frozen`, `runners <name>` has the row `freezing`, and `doctor` warns when no helper can freeze a runner, when one is frozen although no slot is held and when a dead helper left one frozen. The log of the helper is `unmanaged/helper.log`. On Linux the helper needs the systemd user manager of its user (`loginctl enable-linger <user>` for a user that does not log in). On macOS a user without a GUI session (a service account such as `ci`) has no LaunchAgent domain: `unmanaged helper on` says so at once, writes nothing and names the root command `sudo <bin> unmanaged helper on --user <name>`, which installs a system LaunchDaemon `com.al-localrunner.freezer.<name>` that runs as that user; The daemon runs a root-owned copy of the binary, `/usr/local/libexec/al-localrunner/helper/localrunner`, so the user needs no access to the binary that ran the command; before anything is started the command checks that the user can run the copy (`the OS user <user> cannot run <copy>; no helper was started`). Only the root command updates the copy: run it once, and again after every upgrade of the binary (`upgrade` and `helper on` without root cannot do it and say `the helper runs an older copy; run: sudo ...`). `helper off` of the last such daemon and `uninstall` remove the copy. Run as root, `helper on --user` unloads that user's LaunchAgent for the start and removes it only once the daemon runs; a daemon that does not start leaves the agent loaded. The named command carries `--state-dir` and `--config-dir` when they are not the defaults. `sudo <bin> unmanaged helper off --user <name>` removes it; `uninstall` does so for every such daemon that serves its state directory, starts the binary it removes or runs the shared copy, also one of another OS user: run as root it removes them, otherwise it removes nothing and names that command, also with `--dry-run`. While a listener is not found the helper looks every 5 seconds. A runner directory this user cannot read counts as another user's, and `upgrade` names every runner no helper covers.

A waiting slot is an entry of the broker queue for a virtual runner that only slots may use, planned by the same rules as orders (priority, quotas, `[[rule]]` by the client label); a granted slot holds the whole pool, like a running job that takes all its memory and cores, until `slot release` or until its TTL, and survives a broker restart. `status` and the Queue tab of the dashboard show a held slot as a running row `<name> (slot)` on the runner `<name>` with how long it has been held and its TTL (`status --json`: `slots` per broker with `runner`, `held_since`, `held_s` and `ttl_s`; when the filter names a project, a label or a source, only a slot that blocks an order the filter shows is listed). A slot that waits is a row `<name> (slot)` in the state `Waiting` on the runner `<name>` after the queued orders, with how long it waits and what it waits for (`slot of the unmanaged runner waits: needs 16384 MB, 15872 free`), in `status` and on the Queue tab of the dashboard (`status --json`: `waiting_slots` per broker with `runner`, `waiting_since`, `waiting_s`, `wait_reason` and `wait_code`; left out when the filter names a project, a label or a source); a click on a slot row opens the card of its runner. `status <job>` leaves the virtual runner of a registration out of the runners that do not suit an order: it takes only its own slot, and a held slot is named by the wait itself. An order that waits behind it reads `waits for the slot of <name> (held 6 min): ...` in `status`, `status <job>` and the dashboard, and its bound is worded `up to N by the slot TTL, a ceiling and not a forecast` (with orders ahead too: `up to N: M of the remaining slot TTL plus K of the timeouts of the jobs ahead, a ceiling and not a forecast`), because the hook releases the slot when its job ends, usually much sooner; `detail.blocking` of `status --json` and `explain --json` marks the slot with `slot: <name>`. The hooks use the local channel of the broker, like the hub: they run as the OS user of the Actions runner, who must be in `[[local_user]]` of `policy.toml` (`install` adds the user who installed it); no hub has to be running.

What is measured and what follows from it:

- A waiting hook is the Actions step `Set up runner`; its waiting time counts toward the `timeout-minutes` of the job (the GitHub default is 360 minutes), so a job that waits long can time out before it starts its own steps.
- While it waits, the hook writes to the job log what it waits for: its place in the queue of the broker of this machine (`place 2 of 3 in the queue of this machine's broker`; the numbers of other brokers do not count, the slot is on this one), who holds the pool (`held by: job of laptop, running 4 min`) and the reason, on every change and again every 5 minutes; when `--max-wait` runs out, the failure line names the slot, the holders and the wait. `status`, `runners <name>` and the Queue tab show a waiting slot with its place, its wait time, its client label and its priority, and a held slot with its label and priority.
- `gh run cancel` and the `timeout-minutes` of the job do not stop a waiting hook at once. When the slot is granted within about 5 minutes, `JOB_COMPLETED` still runs and releases it. After that time the Actions runner kills its worker (measured on 2.339.1, Linux) and leaves the hook behind; the hook notices that nobody reads its output, withdraws its request (a slot granted meanwhile is released) and writes `the job of this hook no longer exists` to its log. It notices this within seconds on Linux and macOS, and on Windows with the next line it writes (every 5 minutes at the latest). A force-cancel kills nothing on the machine: the hook goes on waiting, and only `--max-wait` ends it.
- Several `slot acquire` can wait for one runner name at a time (a hook that is still waiting when the next job asks): they are one waiting slot, placed by the oldest request, and the grant answers all of them, so a newer request never denies a waiting one. A request that gives up (`--max-wait`) or whose hook is killed leaves the others as they are; a `slot release` from a waiting connection withdraws only its own request. The hooks name their job (`GITHUB_RUN_ID`, `GITHUB_RUN_ATTEMPT` and `GITHUB_JOB`), so the `job-completed` hook ends the requests and the hold of its own job and of the jobs of this runner that asked before it, and never those of a newer job. The hold of a job that was killed without `job-completed` is therefore freed when the next job of the runner ends. The cost: when the Actions listener crashed and its old job still runs beside a new one, the old job loses its reservation if the new one ends first. The jobs of one matrix share this name, so one of them can end the request of another. A release that names no job (by hand, or a hook older than 0.39.0) ends the hold and every waiting request of the name. A slot that several jobs were granted is held until the newest of them releases it or its time to live ends. A wait ended that way exits 0, and the hook writes `the wait for the slot of <name> was ended by a slot release, which the end of its job sends; no slot is held`.
- The slot holds the whole pool, so one Actions runner runs one job at a time, and several Actions runners on one machine run one after another behind slots of the whole pool. This is a documented limitation; `unmanaged add` prints it.
- The hook fails open: when the broker cannot be reached or denies the slot, the job starts at once and the reason is appended to the hook log (`--log`); `slot acquire` exits 0 in that case and also after a lost connection it could not restore within 60 seconds. Only an exhausted `--max-wait` exits 1 and fails the job (`no slot within <time>: the pool stays busy`); a hook written by hand without `--max-wait` waits as long as the job lets it. `slot release` always exits 0. `slot` takes the name `unmanaged add` registered; an unknown name is denied and the job starts without a slot. A hook whose `localrunner` binary is not there exits 0 too: it prints one line, appends it to the hook log and the job goes on without a slot (`upgrade` writes this check into the hooks of earlier versions).
- A slot that is never released lapses after the TTL (6 hours by default).

The command group `reserve` is gone: a reservation with a size is replaced by a slot of the whole pool. A runner that has the old hand-written hooks is migrated in this order: (1) move aside or delete its old hook files `<runner-dir>/hooks/job-started.sh|ps1` and `job-completed.sh|ps1`, because `unmanaged add` overwrites only a file whose first lines carry its own marker (`# localrunner unmanaged hook <name>`); a file without it makes the command refuse before it registers or writes anything, with `error: <runner-dir>/hooks/job-started.sh exists and is not written by localrunner; nothing is written`; (2) run `localrunner unmanaged add <name> --kind actions --dir <runner-dir>`; it replaces the old `ACTIONS_RUNNER_HOOK_JOB_STARTED` and `ACTIONS_RUNNER_HOOK_JOB_COMPLETED` lines of `<runner-dir>/.env` where they stand and keeps every other line, so the `.env` needs no manual edit; (3) restart the Actions runner.

## Runner

Executes jobs, one at a time, with the resources declared in `runner.toml`.

Install and start on the broker's machine:

```
localrunner install --role runner
# set keys: localrunner config set runner:<name> <key> <value> (see below and "Changing settings")
localrunner up runner
```

A runner on another machine:

```
localrunner install --role runner
# set keys: localrunner config set runner:<name> <key> <value>
localrunner runner join <host:port> --code-file code.txt --name box --count 2
localrunner up runner
```

`--count N` (1 to 64) creates runners `box-1` … `box-N` from one `runner.toml` template; each has its own directory, key and record on the broker. `--name` wins over `name` in the file; with neither, the machine name is used.

`runner join` copies the template into `runner/<name>/runner.toml`, and that copy wins: later edits of the template do not reach a joined runner, while a runner without an own copy reads the template. `localrunner config set runner:<name>` and `localrunner secret set <name>` make that copy too, so a setting of one runner never reaches its siblings; the template itself is changed with `localrunner config set runner-template <key> <value>`. A runner started with `runner run --config <file>` reads that file only; the file is remembered until the next start without `--config`, also while the runner is stopped, and the commands show and change it. `localrunner runner config <name>` shows the file a runner reads and its path; `--diff` shows the lines in which it differs from the template. A joined runner on the same machine as the broker needs its own state directory (`--state-dir`), different from the broker's. In a container, a file mounted at `/etc/al-localrunner/runner.toml` is read directly instead: `runner join` writes no copy, an edit of the mounted file is picked up by `localrunner reload` or a restart at once, and `runner config <name>` shows the mounted file; the copy is only a template for a start without a mounted file. `--platforms` and `--tags` of `runner join` need a copy, so a container with a mounted file refuses them: set them in the file. Edit the mounted file in place: a tool that replaces it with a new file (`config set`) leaves a running container on the old one, recreate the container then.

A second local runner of one machine is added with `localrunner runner add <name>`: it creates `runner/<name>/` with its own copy of the settings, and `up`, `down` and `autostart` know it from then on (`up` itself creates no runner for a name it does not know). On a machine without a runner it adds the default one too and says so, because `up` starts the default runner only while there is no other. An add that fails removes what it created, and names what it could not remove. With autostart on it prints the `autostart on runner <name>` command and registers nothing itself. Such a runner uses the broker of this machine; `runner join` puts it into the pool of another one. `localrunner runner delete <name> [--yes]` is the reverse, after confirmation: it stops the runner, removes its login autostart and deletes `runner/<name>/` (the key, the logs, the database with any results not delivered yet); links inside it are not followed, and the secret values under `secrets/<name>/` are kept. A login entry is removed only when it runs a `localrunner` binary or its launcher for this installation (the same state and configuration directories); any other is left and named. While it removes the directory it holds the lock of the runner (`runner-locks/<name>` in the state directory), so the runner cannot start meanwhile. It deletes nothing when the runner has a job (also one taken while it was being stopped), does not stop or cannot be shown not to run (another OS user holds it), is an OS service (run `autostart off runner <name> --service` first) or `runner/` or its directory is a link. The broker key stays registered until `runner remove <name>` on the broker.

A runner keeps what it still has to deliver to the broker in an outbox. If the broker has already cancelled or lost a job, its entries can stay pending; `localrunner runner outbox drop [--runner NAME] <job-id>` closes them while the runner runs and prints `closed N entries of <job-id>`. It is refused while the runner still runs that job; without `--runner` it takes the only runner of the installation. A runner that is not running prints `not running` and the exit code is 1.

`localrunner runner cache clean [NAME] [--older-than DAYS] [--dry-run]` removes the named caches of a running runner that no job uses (all of them, or only those unused for more than DAYS days) and prints how many entries and megabytes; without `--older-than` it also removes what lies in the cache folder and is not in the index; `--dry-run` only counts them. A runner whose free disk is below its floor takes no orders. With the cache folder on the volume of the job root the floor is the larger of `[accept] min_free_disk_mb` and `[cache] min_free_gb`; with the cache folder on another volume each floor applies to its own volume (`min_free_disk_mb` to the job root, `min_free_gb` to the cache folder): `runners` shows `not taking orders: N MB free of M MB needed` and `READY no`, and `doctor` warns before that, at twice the floor (at 2 GB when no floor is set). With the cache folder on another volume this early warning covers only the floor of the job root volume (`min_free_disk_mb`); the cache volume is reported once it is below `min_free_gb`. The floor survives a broker restart.

**How the cache is kept in size.** The runner measures the whole folder `<job root>/cache`. Before a job and on a timer it removes the caches unused for longer than `retention_days`, then, while the folder is above `max_size_gb`, first what is not in the index (left by a crash or an older version) and then the least recently used caches. With `[cache] min_free_gb` (off by default; `localrunner config set runner:<name> cache.min_free_gb 20`) it also removes unused content in the same order while the volume of the cache folder (links followed, so a cache linked to another disk is measured there) has less free space than that, and starts no job until there is enough. After a job that failed for lack of disk the runner cleans at once, and the broker gives it no order that needs disk until its next heartbeat. Never removed: a cache a job uses, anything outside the cache folder, and anything behind a link (the index only forgets such an entry, with a warning in the log); when the cache folder itself is a link, content that is not in the index is neither counted nor removed. `doctor` and the start of the runner warn when `max_size_gb` is more than the volume of the cache folder can hold.

Configuration: `runner.toml`. `[env] path` is mandatory: it is the job's `PATH` and the place where programs are looked up. A runner without it does not start, and the runner process's `PATH` is not passed to jobs. Autostart and services give a poor environment, so set the paths explicitly.

A job gets only these variables: `PATH` (from `[env] path`, after the folders of the program versions its profile asks for), `HOME` (from the runner process), `TEMP`, `TMP` and `TMPDIR` (a private directory of the job), `LOCALRUNNER_JOB_ID`, `LOCALRUNNER_CACHE_<NAME>`, `PYTHONUTF8=1` and `PYTHONIOENCODING=utf-8` (so Python writes UTF-8 to a pipe instead of failing on a Windows code page; `[job_env]` replaces either, for example `PYTHONUTF8 = "0"`), the secrets it asked for and everything in `[job_env]`; on Windows also `SystemRoot`, `windir`, `ComSpec`, `PATHEXT`, `PROCESSOR_ARCHITECTURE`. Nothing else of the runner's environment is inherited. Any other variable the jobs need (`JAVA_HOME`, `CARGO_HOME`, `ANDROID_NDK_HOME`) is written in `[job_env]` as `NAME = "value"`; `HOME` written there replaces the detected one. A native build on Windows may need more than the list above: Rust with the MSVC toolchain finds the linker through `vswhere`, which reads `ProgramFiles(x86)`; if a job fails with `linker link.exe not found` although the tools are installed, list the names in `[job_env] inherit` (below). `init` and `runner join` write that list on Windows. `init` and `runner join` write the `HOME` of the shell they run in into `[job_env]`, so you see it in the file; a runner whose file has no `HOME` takes the home directory of the OS user that runs it, so jobs on different runners may see different settings in it (`.npmrc`, `.gitconfig`); to make them the same, set `HOME` in `[job_env]` to a directory of your own. `PATH` (use `[env] path`), `TEMP`, `TMP`, `TMPDIR` and names starting with `LOCALRUNNER_` are refused. A key that is not a setting of `runner.toml` (a variable written under `[env]`, for example) is a warning at start and in `doctor`. The `[programs]` checks run in exactly the same environment, and each check may take `check_timeout_s` seconds (default 10): a program that starts slowly, such as `pnpm` through `corepack` on a cold cache, needs a larger value or a `HOME` where its cache lives.

```toml
name      = "linux-heavy"
platforms = ["linux", "android"]   # optional: the operating system of the machine
tags      = ["gradle", "emulator"]
mem_mb    = 16384              # optional: all host memory
cpu       = 8                  # optional: all host cores
allow_elevated = false         # run as root or administrator
allow_same_user_as_broker = false

[env]
path = "/usr/local/bin:/usr/bin:/bin"

[programs]                     # what to look for on the runner and how to check it
git    = {}
gradle = { check = "gradle --version" }
android-emulator = { check = "emulator -list-avds" }   # a capability name: the check decides

# several versions of one program (see "Program versions" below)
[[programs.test-budget]]
path    = "/opt/test-budget-0.5/bin/test-budget"
version = "0.5.0"

[[programs.test-budget]]
path    = "/opt/test-budget-0.6/bin/test-budget"
version = "0.6.0"

[accept]
min_mem_mb = 8192              # a reserve for heavy orders

[limits]
max_job_timeout_s = 3600       # required: the ceiling of a job's timeout on this runner
enforce       = "kill"        # optional: off | warn | limit | kill; replaces the broker's mode
mem_headroom  = 1.25          # optional: factor of the declared mem_mb (1.0 to 100.0)
disk_headroom = 1.5           # optional: factor of the declared disk_mb (1.0 to 100.0)

[cache]
max_size_gb    = 40
min_free_gb    = 20            # optional: keep this much free on the cache disk
retention_days = 14
evict          = "lru"

[commands]                     # names for clients with mode = "named"
build = "make all"

[job_env]                     # extra variables for every job, service and cleanup hook
JAVA_HOME = "/opt/jdk"
GRADLE_OPTS = "-Dorg.gradle.daemon=false"
inherit = ["ProgramFiles(x86)", "USERPROFILE"]   # exact names copied from the runner process at the start of each job

[[cleanup]]                    # a command run after every job
name      = "labelled-containers"
command   = "sh -c 'docker rm -f $(docker ps -aq --filter label=$LOCALRUNNER_JOB_LABEL)'"
timeout_s = 60                 # 1 to 3600, default 60
on        = ["passed", "failed", "killed", "cancelled", "timeout"]   # default: all
```

`[programs]`: `check` is any command, run in the same environment as a job, and its exit code 0 is all that `doctor` and the registration of the runner trust. `cargo --version` proves that the program starts, not that it does what the projects need (a native build can still fail at link time because the clean job environment lacks a variable). An owner whose projects compile native code makes `check` do a step the project needs, for example a link of a tiny crate or `cargo build --offline` of a fixture. The runner and `doctor` know nothing about any toolchain.

The key of a `[programs]` entry is the name of a capability and by default the name of the program. With a `check` and no `path`, the name is not looked up in `[env] path`: the exit code of the check decides, so a key such as `android-emulator` is offered when `emulator -list-avds` succeeds. Without a `check` the name is looked up in `[env] path`; with a `path` the file must exist. A check that fails or takes longer than `check_timeout_s` (default 10) only means that the program is not offered: the runner keeps running, and `doctor`, `runners` and `status` show the program as not found. A capability that has no command to check goes to `tags`.

**Program versions.** The runner does not detect versions: the owner writes them. An entry takes an optional `version` (one to four numbers separated by dots, for example `"2.45.1"`); several versions of one program are a list of entries `[[programs.<name>]]`. A profile asks in `programs` for `name` (any version), `name@0.6` (the number starts with these parts: `0.6` matches `0.6.2`, not `0.60.0`) or `name>=0.6` (this version or newer). Missing parts count as zero in comparisons. Rules:

- Of the versions that satisfy the requirement the newest is taken; with a bare `name` it is the first entry of the list that passed. An entry without `version` satisfies only a bare `name`. Several requirements on one program (from a `needs` set and the profile, for example) must be met by one version.
- In a list of two or more entries each needs both `path` and `version`, and a version is declared once. When an entry has both `path` and `version`, `path` is absolute and its file is named after the program (the extension aside). A program name has no `@`, `>` or `=`. A broken rule is a file error.
- `check` and `check_timeout_s` belong to each entry, and the check of an entry with `path` and `version` runs with the folder of that file first in `PATH`, so `check = "test-budget --version"` tests that version. A version that fails is not offered, the others stay; `doctor` and `programs not found` name it (`test-budget 0.5.0`).
- A job whose profile lists the program gets the folder of the chosen entry first in `PATH` (only an entry with `path` and `version`; several folders in the order of the profile's `programs`), in its steps and cleanup hooks, not in runner services. Before the first step the runner checks that each requested name still resolves to the right file; if an added folder holds another program of the same name, the job fails and names both paths. A job also fails at start when no declared version fits any more (after a `reload`, for example). A cleanup hook that runs after the runner restarted gets the plain `[env] path`.
- `runners --wide`, the runner card and the dashboard show `git; test-budget 0.5.0, 0.6.0`; a refusal reads `needs test-budget@0.6, runner has 0.5.0`. `when.programs` and `programs` of a variant take the same syntax.
- `localrunner config set runner:<name> programs.<program>.version 0.6.0` changes a single entry. A list is read and replaced only as a whole: `localrunner config set runner:<name> programs.<program> '[{ path = "...", version = "0.5.0" }, { path = "...", version = "0.6.0" }]'`.
- The hub, the broker and the runner all have to be of a release with program versions. An older hub or broker does not know `name@0.6` and refuses the order instead of placing it wrongly; an older runner declares no versions, so a versioned requirement does not fit it. The broker moves `broker.db` to schema 14 (a copy `broker.db.bak-13` is kept), which an older broker does not open.

Runner services (a build daemon, an emulator) are described in `[service.<name>]`: `start`, `ready_check`, `stop`, `ready_timeout_s`, `memory_mb`, `lifetime` (`per_job`, `idle`, `keep`), `idle_timeout_s`, `max_lifetime_s` (mandatory), `reuse`. The format is in section 3.11 of the architecture document.

Each runner reports where it runs (`environment`: `host` or `container`; a container is recognised by the marker file `/.dockerenv` or `/run/.containerenv` on Linux, so a Windows container reads as `host`, and a runner older than this field reports nothing and counts as on the machine). A runner also reports the OS it runs on (`os`: the release name on Linux, else `windows` or `macos`); the Nodes tab shows it, and the free disk, on the machine card. The dashboard Nodes tab uses the environment to put the runner in the "in a container" column; it does not change how orders are routed. The side card of a runner also lists its secrets and the names of its job environment variables: per `[secret.NAME]` the name, the kind of its source (`env`, `file`, `keychain`) and whether it gives a value now (the variable is set in the runner process, the file exists), and the names from `[job_env]` and its `inherit` list; a value is never sent. The state is read when the runner reads `runner.toml`, so a changed variable or file shows after `reload` or a restart.

### Local and joined runners

`localrunner runners` shows the kind of each runner: `local` or `joined`. `localrunner runners NAME` and `secret list --runner NAME` take the name with or without the `local:` prefix. A runner whose process runs but has not reported to its broker yet is shown as `starting` (a line under the table, and the key `starting` of `--json`), so a slow start can be told from a dead process; `status` shows it too, and such a runner is never shown as `offline`. After a broker restart a runner that had a job is `busy` for up to 60 s while it reconnects (`"reconnecting": true` in `--json`).

| | Local runner | Joined runner |
| --- | --- | --- |
| How it connects | Over the local channel of the broker on this computer (any OS user the broker lets in connects this way); it needs no `broker.toml` and no key | By key (`join`), over the network or from a container, even if it is on the same computer |
| Its name | `local:<name>` | The name it was given when it joined |
| Zone toward the client | `local`, when it runs as the same OS user as the client | `shared`, `lan` or `remote`, never `local` |
| Steps it runs | The steps of its zone, in the client's directory | The steps of its zone: in the client's directory in `shared`, in a work folder of the job in `lan` and `remote` |

Consequences:

- A joined runner on the same computer as the client is never in the zone `local`, because the broker cannot prove that it sees the client's directory; the owner may put it in `shared` with a `[[shared]]` block of `policy.toml`.
- **A broker serves only the runners of its own machine.** Its WSL, virtual machines and containers count as that machine; a runner that connects from another one is refused at `join` (before the code is spent) and at every connection, with the reason and the way out: install a broker on that machine and add it to the hub (`localrunner hub join`). Its key stays and `runners` and `doctor` show why it is refused; an older runner tries again later. Hubs are not checked. `localrunner policy allow-remote-runner <runner>` lets one runner in (also a local machine the broker does not recognise, such as a Hyper-V switch or a Docker network with its own name), `localrunner policy remove-remote-runner <runner>` takes it back from the next connection. It guards against mistakes and is not a security boundary.
- A local runner and the hub find the address of the local broker before every connection attempt, so a broker that becomes an OS service after they started is reached without a restart.
- To make a runner work in the client's directory, run it as a local runner: start it with no `broker.toml` and no key on the client's computer.
- An order that no registered runner can take is rejected at once, not queued, with the reasons of each runner (a secret that no known runner declares counts like memory above every runner); an order whose only fitting runner is known but offline waits in the queue until one of them is back, for an hour at most. The wait names them: "the matching runners are offline: <runners>" for runners that are away and "runner X has not reported its secrets yet" for an online runner whose secret declarations the broker does not know yet (an older runner, or one restored from `broker.db` until it reconnects: it counts as one that may declare the secret). Both kinds are under the same single timer, so a runner that never reports does not hold the order for ever. Whenever a runner reports its secret declarations the broker checks the waiting orders again and refuses at once those that no known runner can supply, with the reasons of intake; a runner older than 0.18 does not report them, so an order that asks for secrets does not start there any more. After the hour its broker gives the order back and the hub places it at another broker where it fits (not at the one that gave it back), or refuses it with `rejected_runner_offline` when there is none. A runner that comes online meanwhile takes the order at once, one of another broker through the hub, which checks waiting orders every 15 seconds. Find it with `localrunner jobs` (`--json` shows the state `rejected_no_matching_runner`); `status <job>` and `history show <job>` do not know a rejected order. When a waiting order is not moved to another broker, `status` shows `(not moved: ...)` and `explain <job>` the line `not moved:` with what each other broker answered (unsuitable, would wait and for what, would refuse it, did not answer); the verdict appears after the first check. `status` gives one short line per broker with the main cause; `explain` gives the reasons in full, each once with the runners it applies to, and unmanaged runners are not listed.
- A runner in a container cannot be local: it has no local channel to the broker, so it is always joined.
- An older broker does not report the kind; the column is then empty.

### Resource limits, cleanup and foreign load

The `cpu`, `mem_mb` and `disk_mb` of a profile limit the job itself by default in the `warn` mode: the runner records the peaks of every job, writes a warning to the job log when the `mem_mb` or `disk_mb` ceiling is exceeded, caps the CPU share to the declared `cpu` and limits the process count; nothing is killed unless `kill` is chosen. Turn it off with `[resources] mode = "off"` or `[limits] enforce = "off"`. This default changes the behaviour of existing installations. Peaks are recorded in any mode (`peak_mem_mb`, `peak_disk_mb`): see the `PEAK_MEM_MB` and `PEAK_DISK_MB` columns of `history`, and `history show`, `jobs`, `explain`, `status --json` and the dashboard. A dash in a peak column means "not measured" (a job without a declared `disk_mb` and without directories to measure has no disk peak), while `0` means measured and empty. A job that starts a container (`docker run ...`) is measured by its own process tree only: the memory used inside the Docker VM or the container is not part of the peak, so the peak of such a job is small and its declared `mem_mb` cannot be compared with it.

**CPU quota.** A job that was at the CPU quota its `cpu` gives it for a noticeable time (at least 1 second and 5% of the run) says so in one line at the end of its log, also when it passed: on Linux `localrunner: held back by the CPU quota (6 cores) for 12 s of 80 s; raise cpu in the profile or lower the parallelism`, the periods the kernel throttled; on Windows `localrunner: ran at its CPU quota (6 cores) for 12 s of 80 s (an estimate); ...`, the stretches in which the job used at least 95% of the quota, because Windows does not report the time it held a job back (the pauses it makes are not counted, so the job was slowed for longer than the figure says). The same time is in `explain`, `history show` (the row `cpu`), the end of `wait`, the job card of the dashboard and as `cpu_held` (`held_ms`, `run_ms`, `cores`) in `--json`. Tests that fail on time limits and differ from run to run are a typical sign: run fewer threads than `cpu`, or raise `cpu`. Nothing is shown when the quota is not below the number of cores of the machine, in the mode `off`, and where the OS sets no quota (macOS, Linux without the `cpu` cgroup controller).

An order the broker refuses at intake (more than the pool can ever give, a name no runner list has, a secret not allowed for the label) is recorded: `history` shows it with the state `rejected` and `history show` gives the reason; `history --result rejected` lists only these. The dashboard shows the same state. `explain <job>` answers for such an order too and names the unmet requirement (`r1: bash not found`: the runner has no `bash` on its PATH).

Every order that left the queue keeps its end reason and who ended it: the `--as` label of `cancel`, the sender label for an order withdrawn because its sender is gone (`sender_gone`), `upgrade` or `down` for a job of a runner stopped by `upgrade --cancel` or `down --cancel`, `lock` for a job of a runner that stopped while an upgrade lock held it in drain, `broker` for a refusal; an unknown actor is left out. `status --recent [N|DURATION]` lists them after the queue (the last 10 without a value, or e.g. `--recent 2h`), `history` has them in its last column `REASON` (`cancelled by upgrade: runner_stopped`), and `--json` in `reason` and `cancelled_by`. `upgrade --cancel` prints the jobs it cancels (those of the runners it stops), the jobs of other machines that keep running, if any, and every order that stays queued. Its question counts only the jobs it cancels. A runner the broker reports by its bare name is matched to this installation by name only, so a same-named runner of another machine is not told apart; the list says so for such jobs.

A run that ended `runner_restarted` names the cause the runner knows, in `explain`, `history show` (and `--json`) and the card of the dashboard: `cause: stop_requested at <UTC time>` (the runner was asked to stop by a signal or its service manager), `cause: machine_rebooted` (with `, stop requested at <UTC time>` when the runner saw the stop first), or `cause: unknown` (a crash, a kill, a lack of memory, or a job started by an older runner).

- **Modes.** Broker `policy.toml` `[resources] mode` or the runner's `[limits] enforce` (the runner owner's value wins): `off` (explicit) limits nothing and records peaks only, `warn` (the default) writes a warning line to the job log, `limit` holds the job's memory at the ceiling through the OS without killing it (allocations beyond it fail on Windows, the job is throttled on Linux; disk behaves as in `warn`), `kill` ends the whole process tree and the job fails with the reason `resource_exceeded` and the text `declared mem_mb exceeded: declared X MB, ceiling Z MB, peak Y MB; ceiling = mem_mb × 1.25; the peak is a lower bound: the job was stopped there; raise mem_mb in the profile`. The peak is a lower bound, because the job was stopped there (in `limit` the text says `the job was held at the ceiling`), and `× 1.25` is the ratio of the ceiling to the declared `mem_mb`. In `limit` a job that fails after the OS limit was actually reached (Windows: the Job Object's peak commit reached the ceiling; Linux: the scope's `memory.events` counted `high`, `max` or an OOM kill) also gets `resource_exceeded` with the peak and keeps its exit code, and its log ends with `localrunner: failed at the memory ceiling: ...`; any other failure keeps its own reason. A runner of an earlier version gets `warn` instead of `limit` from the broker; `runners` marks it `(limit mode not supported: runs as warn; ...)` and gives the reason: an earlier version, or no systemd (`enforcement watcher`). A container has no systemd, so no limit per job is applied there and `limit` runs as `warn`; the limit of the whole runner is set by Docker (`mem_limit` and `cpus` of the service in `install/compose.yaml`). Turn `kill` on after a history of peaks has accumulated.
- **Ceilings** (only when the mode is not `off`): memory is the declared `mem_mb` times `mem_headroom`, disk is `disk_mb` times `disk_headroom` (a factor from 1.0 to 100.0, default 1.25). CPU is the declared `cpu` cores of CPU time: a share, not pinning to cores, a hard cap, never a reason to kill. The process count is limited to `max(512, cpu * 256)`. A job that exits with code 0 while its peak was above the ceiling stays passed.
- **Mechanisms.** Windows: a Job Object (memory, CPU rate cap, process limit); its memory limit is 10% above the ceiling in `kill` and at the ceiling in `limit`. Linux: a cgroup v2 scope through `systemd-run` (`MemoryMax`, `CPUQuota`, `TasksMax`) when the controllers are delegated to the user; `limit` adds `MemoryHigh` at the ceiling (throttling and reclaim, swap allowed) and keeps `MemoryMax` 10% above it. A runner that is a Linux system service has no user manager, so it makes the job cgroups itself in the cgroup subtree its unit delegates to it (`Delegate=yes`, written by `autostart on runner <name> --service`): it moves itself into a `runner` leaf, enables the memory controller for the children and writes the same values to `memory.high`, `memory.max`, `cpu.max` and `pids.max` of a cgroup per job. This needs the memory controller in the unit's cgroup and Linux 5.14+ (`cgroup.kill`, so a forking tree is killed whole); otherwise the runner reports `watcher`. A unit installed by an earlier version has no `Delegate=yes`: reinstall it (`autostart off runner <name> --service`, then `autostart on runner <name> --service`); until then `limit` runs as `warn` there, and `doctor` says so. Otherwise, and always on macOS, a user-space watcher samples the process tree about every 250 ms and kills it above the ceiling; there `limit` behaves as `warn`; CPU is lowered with the process priority (`nice`), and the process count limit does not apply. The watcher measures RSS on Unix, so the figures are approximate there (on Windows it is the commit). The runner reports `enforcement = os` or `watcher` (see `runners` and the dashboard); a `watcher` runner does not announce `limit`, so the broker sends it `warn`.
- **Disk.** A watcher sums the files in the job's working directory and in its private temporary directory `<runner state dir>/tmp/lr-<job-id>` about every 2 seconds (symbolic links are not followed; the shared system temp is not measured). `TEMP`, `TMP` and `TMPDIR` of every job point to that directory, which is always used, created before the first step and removed after the job (also after kill or cancel; up to 8 attempts 250 ms apart, since on Windows files of a just-killed process are briefly locked); after a runner crash everything under `<state dir>/tmp` is removed when the runner starts. This changes where jobs write temporary files. Before a job starts the runner checks the free space of the working volume against `disk_mb` times the factor. A job that fails while a step reports that the disk is full (`No space left on device`, `os error 28`, `os error 112`, `ENOSPC`, `not enough space on the disk`) ends `failed` with the reason `disk_insufficient`, as an environment failure and not a result of the job; a passing job is not changed. When no step had started, the hub places the order again by itself on a runner that has not had it, one try per runner, also at another broker; when a step had run, only a profile with `retry_on_disk = true` is placed again, because its steps may then run twice. The log and `wait` get the line `=== retry: runner R of broker B ran out of disk: ...; the order is placed again ===`, and the attempt stays in `history` of its broker as `failed` with the reason `moved`. An untried runner that is busy or offline is waited for, and while a joined broker is silent the order waits without a limit (`cancel` ends it). When no runner is left the job ends `failed` with `disk_insufficient`. The hub and the brokers must be 0.34.0 or newer.
- **Cleanup.** `[[cleanup]]` commands run after every job outcome (`on` defaults to all of `passed`, `failed`, `killed`, `cancelled`, `timeout`) with the environment `LOCALRUNNER_JOB_ID` and `LOCALRUNNER_JOB_LABEL` (`lr-<job id>`). A hook failure never changes the job result: a warning goes to the job log and the diagnostics. A job cut short by a runner crash or restart gets its hooks once, at the next start, as `killed` (before its result `runner_restarted` is sent), so a hook must be idempotent. Hooks do not run for orders rejected at intake. What to clean (labelled containers, build daemons) is up to the owner's command; the core knows no tools.
- **`[job_env]`** adds variables to every job and hook; `PATH`, `TEMP`, `TMP`, `TMPDIR` and `LOCALRUNNER_*` are forbidden; `HOME` is allowed. `inherit` is a list of exact variable names (no patterns) that the runner copies from its own process at the start of each job, so a change of the machine leaves no stale copy in the file; a name that is not set there is skipped and `doctor` lists it, an explicit `NAME = "value"` wins over an inherited one, the same forbidden names apply, and a name that is also a `[secret.<name>]` of this runner is refused when the file is loaded (secrets are never inherited). Only the owner of the runner writes the list: a profile cannot ask for more. `doctor` also warns when `cargo` is in `[programs]` on Windows and neither `inherit` nor `[job_env]` has `ProgramFiles(x86)`. A variable literally named `inherit` cannot be set. `LOCALRUNNER_JOB_LABEL` reaches the job environment only if at least one `[[cleanup]]` exists.
- **Foreign load.** Runners send the free memory and CPU load of their machine with the heartbeat. With `[admission] foreign_load = "wait"` an order waits while foreign processes leave too little (`busy with foreign processes: CPU 95%, 4 cores needed`, visible in `status` and `explain`); running jobs are never paused. The CPU of the broker's own jobs on the same machine is not counted as foreign. macOS reads `vm_stat` and `ps`. Runners that send no load (older ones) are admitted as before.
- **Not in this version:** disk I/O limits, core pinning, pausing running jobs, a Docker socket proxy, OS disk quotas.

The database `broker.db` moves to schema 2 on the first start (a copy `broker.db.bak-1` is kept). The two new `history` columns stand before `BROKER`: shift column numbers in scripts. The details are in section 3.14 of the architecture document.

`localrunner doctor` warns when a runner registered with a broker runs another version than this binary (`runners` marks the same mismatch); upgrade such a machine with `localrunner upgrade`.

`doctor` reads the environment of the unit that runs the role (`Environment=`, `EnvironmentFile=` and drop-ins of the systemd unit), not only that of the shell, so a secret given to a service is not reported missing.

Permissions:

- A runner executes commands from orders and runs as the user who started it. For other people's clients, create a separate restricted OS user.
- A runner refuses to start as root, administrator or SYSTEM without `allow_elevated = true`.
- If the broker is not a service, admits other clients (`[listen]` or a foreign `[[local_user]]`) and lets them run any command, a runner under the same OS user will not start. Options: run the runner under another user, run the broker as an OS service, set `[commands] default = "named"` in `policy.toml`, set `allow_same_user_as_broker = true` in `runner.toml` (you accept the risk), or put `accepted_risks = ["same-os-user"]` at the top of `policy.toml`: the broker owner accepts the risk for every runner of the machine, the warnings of `doctor` and `policy check` for it go away, and `policy check` lists it as `accepted risk`.

## Several machines

Order: the broker first, then the rest.

1. Broker machine. `install --role broker`, set `[listen]` and `[networks]` in `policy.toml`, start it (`broker install-service` for permanent operation).
2. For each client machine: on the broker `broker add --name <name> --label <label>`; on the client `install --role hub`, `hub join <host:port> --code-file code.txt --name <broker name>`, `up hub`.
3. For each machine with runners: on the broker `broker add --runners N --address <host:port>`; on the machine `install --role runner`, edit `runner.toml`, `runner join ...`, `up runner`.
4. Check: `localrunner doctor`, `localrunner runners`, `localrunner brokers`.

Only the broker needs an incoming port. There is no automatic broker discovery on the network; enter the address by hand.

## Docker Compose

Files: `install/Dockerfile`, `install/compose.yaml`, `install/policy.toml`, `install/runner.toml`. The published image holds only the binary on top of `debian:bookworm-slim` (a shell, glibc, CA certificates) and does not run as root; it stays minimal. Every release publishes it as `ghcr.io/alexpantiukhin/localrunner:<version>` and attaches a `compose.yaml` that uses it.

The standard way to run a runner is an image of your own that `compose.yaml` builds itself, with no repository and no separate Dockerfile: the runner service has `build: dockerfile_inline`, where you pick the base OS and the packages in one visible list, and the binary is copied from the published image of the same version:

```yaml
runner:
  build:
    dockerfile_inline: |
      FROM debian:bookworm-slim
      RUN apt-get update \
          && apt-get install -y --no-install-recommends ca-certificates git python3 \
          && rm -rf /var/lib/apt/lists/*
      COPY --from=ghcr.io/alexpantiukhin/localrunner:<version> /usr/local/bin/localrunner /usr/local/bin/localrunner
      # ... directories, ENV and USER as in install/compose.yaml
```

The binary is static, so any base works: for alpine write `FROM alpine:3.21` and `RUN apk add --no-cache ca-certificates git python3`. The build runs once and is cached (`docker compose build runner` after a change of the list); starting the container needs no network, the runner does not run as root and `cap_drop: [ALL]` stays. Which way to use: packages of the OS (git, python, a C compiler, anything with shared libraries or `libexec`, which a mounted directory cannot carry) go to `dockerfile_inline`, so that `[programs]` finds them; large toolchains (node, java, rust) that you do not want to rebuild into the image go to a directory of the host or a volume as `<tool>/bin`, mounted into the runner container and named in `runner.toml`: `[env] tools_dir = "/opt/tools"`. The `bin` directories found there are appended to `path`; `localrunner reload` picks up a directory filled later. If the directory for sockets, `/run/al-localrunner`, is not writable by the user the container runs as, the runner uses `ipc/` of the state directory. The runner reads the mounted `./runner.toml` directly: an edit in place and `localrunner reload` (or a restart) is enough. In a container the memory and the cores are limited by Docker, not by `[limits] enforce = "limit"` (it needs systemd and runs as `warn`; `runners` says so): set `mem_limit` and `cpus` of the service. Always give the image tag explicitly, also in `COPY --from`. A checkout of an unreleased version has no published tag yet: copy the binary from the image the `broker` service builds (`COPY --from=al-localrunner:<version>`).

Updating Linux runners in Docker: `localrunner upgrade --compose FILE` (repeatable) takes the compose file you name: it sets every `al-localrunner:` and `al.localrunner:` image tag in it to the new version, then (after the question, `--yes` agrees, `--dry-run` only lists) runs `docker compose -f FILE up -d --build` for the services that carry a tag and have no running job. A runner is matched to its jobs by its `--name`, else the `hostname` of the service, else the service name. A runner with a running job is named with the command to run when it is idle, and the other services of the file (the broker) wait with it; a file that is not named, Docker on another machine and runners outside Docker are never touched. Without `--compose`, `upgrade` prints for each compose file that started a running `localrunner` container of this machine and still names another tag the ready command `localrunner upgrade --compose FILE` (the files come from the containers Docker reports; nothing is searched on disk or changed). By hand: change the tag in your `compose.yaml` to the new release image, then `docker compose pull` and `docker compose up -d`; the tools directory stays as it is. The state volume keeps the runner key and the join record, so nothing is joined again. Check the result with `localrunner runners`: every runner shows the version it registered with (the VERSION column, highlighted when it differs from this binary; `runners <name>` also names the version of the binary; also in `--json` and on the dashboard), a runner that has not registered since the update shows `unknown`.

A custom image (the `dockerfile_inline` of `compose.yaml` does this) must create these directories and give them to the user the process runs as (the official image and the example use `65532:65532`): `/var/lib/al-localrunner` (state, `LOCALRUNNER_STATE_DIR`), `/etc/al-localrunner` (configuration, `LOCALRUNNER_CONFIG_DIR`), `/run/al-localrunner` (Unix sockets). Without them the process stops with `cannot create /run/al-localrunner: Permission denied`.

```
docker compose -f install/compose.yaml up -d broker
docker compose -f install/compose.yaml exec broker localrunner broker add --runners 1 --address broker:7443
docker compose -f install/compose.yaml run --rm -e LOCALRUNNER_JOIN_CODE runner localrunner runner join broker:7443 --config /etc/al-localrunner/runner.toml --name runner
docker compose -f install/compose.yaml up -d runner
```

The code that `broker add` prints is a secret and must not go on a command line, where other users of the machine see it: put it in the environment of your shell first (`read -rs LOCALRUNNER_JOIN_CODE; export LOCALRUNNER_JOIN_CODE` in bash, `$env:LOCALRUNNER_JOIN_CODE = Read-Host` in PowerShell) and pass the variable by name, as `-e LOCALRUNNER_JOIN_CODE` above (without `=value`), or use `--code-file -` with the code on standard input (`run --rm -T`) or `--code-file <file>` with a file mounted into the container. In a container `runner join` needs `--config /etc/al-localrunner/runner.toml` (the mounted file, which the runner then reads directly) and `--name`: the name the runner has in the pool (otherwise the container's host name).

Policy: edit `install/policy.toml`, then `docker compose exec broker localrunner policy reload`. The broker port is published on `127.0.0.1:7443`; for other machines replace the address with the host interface. A runner in a container does not see host files and takes only orders with a commit.

Docker Desktop (Windows, macOS). The runner runs inside the Docker virtual machine, so:

- **Memory.** `runner.toml` is checked against the memory of the machine the runner sees, and in a container that is the virtual machine, by default much smaller than the memory of Windows: `mem_mb = 12288` on a VM of 7944 MB stops the runner with `mem_mb = 12288 is more than this host has (7944); declare at most 7944`. Raise the VM limit in `%UserProfile%\.wslconfig` (`[wsl2]`, `memory=16GB`; on the Hyper-V backend in the Docker Desktop settings) and apply it with `wsl --shutdown`: a change restarts WSL and **every** container of Docker Desktop, also the ones that have nothing to do with the runner. `cpus` and `mem_limit` of the service limit the runner inside the VM.
- **A broker on the host.** A broker that runs on the host (`[listen] address = "127.0.0.1:7443"`) is reached from the container as `host.docker.internal:7443` (Docker Desktop resolves the name; on Linux Docker add `extra_hosts: ["host.docker.internal:host-gateway"]` to the service and let the broker listen on an address the bridge reaches). Create the code with `localrunner broker add --runners 1 --address host.docker.internal:7443` and join with `runner join host.docker.internal:7443 ...` as above; `install/compose.yaml` has the broker in a container, then the address is `broker:7443`.
- **The directory of sockets.** `/run/al-localrunner` must exist and belong to the user the container runs as: the `dockerfile_inline` of `install/compose.yaml` creates it; in an image of your own add `mkdir -p /run/al-localrunner && chown <uid>:<gid> /run/al-localrunner`, otherwise the runner stops with `cannot create /run/al-localrunner: Permission denied`.


## Project profiles

`.localrunner/profiles.toml` in the project's repository:

```toml
[profile.rust-unit]
command   = "cargo test --workspace"
timeout_s = 900                     # or leave to the run: --timeout
mem_mb    = 4096
cpu       = 4
tags      = ["cargo"]
zones     = ["local", "shared"]

[profile.rust-gate]
timeout_s = 1800
zones     = ["local", "shared"]
steps = [
  { name = "fmt",  command = "cargo fmt --all --check", timeout_s = 120 },
  { name = "test", command = "cargo test --workspace",  timeout_s = 900, mem_mb = 8192 },
]
```

A profile has either `command` or `steps`. A failed step stops the job; `continue_on_failure = true` lets it go on. The fields in one place (section 5 of the architecture document has the reasoning, `localrunner profile check` has the last word):

**Encoding of step output.** The log is UTF-8. On Windows many native programs print in the OEM code page of the console (cp866 on a Russian system), so the runner reads the output line by line: a line that is valid UTF-8 is kept, any other line is read in the OEM code page. On Windows a line is decided as a whole, separately for stdout and stderr; a line without its end is passed on after 300 ms, so a progress line does not wait for a newline. The code page of the console is not changed (no `chcp`). A declared secret is masked in both encodings. On Linux and macOS bytes that are not UTF-8 are shown as the replacement character.

| Field | Required | Default | Meaning |
|---|---|---|---|
| `command` or `steps` | one of the two, never both | none | one command, or an ordered list of steps; a zone variant `[profile.X.zone.<zone>]` may replace them |
| `timeout_s` | no, or `--timeout` in the run | none, no unlimited run | job timeout in seconds, above zero; without it (and without a timeout on every step, which then add up) the run must bring `--timeout`; the policy ceiling rejects an order that exceeds it, the runner ceiling makes a runner unsuitable |
| `mem_mb`, `cpu` | no, or `--mem` and `--cpu` in the run | none | memory and cores the job holds while it runs; a value that neither the profile nor every step declares must come with the run, otherwise the order is refused and names the missing flags |
| `disk_mb` | no | `0`: nothing is reserved | disk the job holds while it runs; has no flag |
| `full` | no | none | the name of the profile of the full run (one that declares `timeout_s`, `mem_mb` and `cpu`): its values are the upper bound for a narrow profile that leaves them to the run; only `profile check` and the skills read it |
| `programs` | no | empty | names, or `{ name = "...", check = "..." }`; a name may carry a version requirement, `name@0.6` or `name>=0.6` ("Program versions" above); the runner must have each (a `check` command must also exit with 0). List every program the commands run: the command text is not read, so a profile without `programs` can reach a runner that lacks the program |
| `platforms` | no | empty: any platform | platform names the profile runs on, matched against the platforms a runner declares (a runner that declares none declares the one of its operating system: `windows`, `linux` or `macos`, so it takes profiles naming it, which it did not before; an explicit list replaces it); `[profile.X.platform.<P>]` overrides `command`, `steps`, `timeout_s`, `mem_mb`, `cpu`, `disk_mb` for one platform |
| `tags` | no | empty | resources the job holds for the run |
| `exclusive` | no | empty | tags that no other running job may hold meanwhile |
| `exclusive_dir` | no | `false` | `true` lets the orders sent from one directory (the worktree root, else the current directory) on one machine run one at a time in the zones `local` and `shared`, where a job works in that directory; see "The client's directory" below. Needs 0.39.0 |
| `labels` | no | empty | free-form names for the broker policy (`label` in a rule); not requirements |
| `cache` | no | empty | named runner caches kept between runs of the project; The timeout must cover a cold cache: the first run after the cache key changed (a new client, project or cache name, or a cleaned cache) builds everything from scratch, while a warm run fits the same `timeout_s`. A cold-cache timeout is the one that happens on the first run only, in a step that is slow and not hung (its output keeps coming until the cut), and passes on the next run with the same profile. |
| `retry_on_disk` | no | `false` | `true` lets the hub place the order on another runner also when a step had already run before the disk ran out (the steps may run twice); without it only an order whose first step had not started is placed again. Needs 0.34.0 |
| `services` | no | empty | runner services the job needs |
| `secrets` | no | empty | secret names (never values); the policy decides who may request them |
| `zone` / `zones` | yes, for a profile with `command` or `steps` | none | the farthest allowed zone (`zone = "shared"` means `local` and `shared`), or the list of allowed zones (`zones = ["local", "shared"]`); never both. Every zone is written out: `zones = ["local", "shared", "lan", "remote"]`. The common `command` or `steps` run only in `local` and `shared`; `lan` and `remote` get code only from their own `[profile.X.zone.<zone>]` block or a variant, and a list that names zones without steps is narrowed to the zones that have steps. `profile check` prints the zones a profile can really run in and warns about a zone named in `zones` (also one inherited from `[needs.X]`) that has no steps, so `--strict` fails; `submit` and `submit --dry-run` print the same warning. The `zone` shorthand gives no such warning. A profile with a common block and neither key is refused, that profile only (the others stay usable), with `` a profile with `command` or `steps` must name its zones, for example zones = ["local", "shared"] (every zone: ["local", "shared", "lan", "remote"]) ``: add the key. A profile made only of `[profile.X.zone.<zone>]` blocks needs no key, and `zone` or `zones` inherited from a `[needs.X]` set counts as set |
| `variant.<name>` | no | none | `[profile.X.variant.<name>]` with `when = { zone = [...], platforms = [...], tags = [...], programs = [...], runner = [...] }`, `command` or `steps`, and optionally `programs`: the steps of the runners that match every key given (each key a list, any value of it); the first match in name order wins, a profile without a match keeps the steps of the runner's zone or the common steps; a variant keeps the step names of the common steps. `programs` of a variant (same syntax as the key of the profile) fully replaces the list of the profile for the runners the variant matches (nothing is merged, so it names every program that any step of the variant needs): such a runner must have these programs, is not tried with a later variant when it lacks one, and the `PATH` of the job is built for them ("Program versions" above); without the key the variant keeps the list of the profile (`programs = []` asks for none). Example: `programs = ["python"]` in the profile and `programs = ["python3"]` in the variant for `platforms = ["macos"]`. The hub and the broker need a release newer than 0.41.0: the hub does not send such an order to an older broker and names it in the refusal. Use a variant when one zone holds machines that need different commands (for example Windows and Linux runners in `remote`) The key was `os` up to 0.42.0: it is now refused (`os` is not a key of `when`: use `platforms`), so upgrade the hubs and clients before changing profiles. |
| `needs` | no | none | name of a `[needs.<name>]` set to inherit from; the profile's own fields win |
| `args.<name>` | no | none | a named argument filled with `--arg name=value` |

Keys of a step: `name` and `command` and `timeout_s` (required), `continue_on_failure` (default `false`), `mem_mb`, `cpu`, `tags`, `secrets` and `requires_env` (optional; a step's `requires_env` names variables that only this step needs, and the job needs the union with the profile's own). Step names are unique, and the step timeout runs inside the job timeout. Resources are taken once for the whole job: the maximum over the steps of `mem_mb` and `cpu` (a step without its own value takes the profile's), and the union of `tags` and `secrets`. `[needs.<name>]` takes the shared requirement keys: `timeout_s`, `mem_mb`, `cpu`, `disk_mb`, `programs`, `tags`, `exclusive`, `exclusive_dir`, `cache`, `services`, `secrets`, `zone`, `zones`, `platforms`. An unknown key is rejected with its name, and only the profile that has it becomes unusable: running that profile is refused with the error, the other profiles of the file stay usable (so a repository can start using a key of a newer release without stopping the queue of those who have not upgraded yet), and `profile check` names every broken profile and exits 1. Invalid TOML still refuses the whole file. There is no `env`, no working directory and no retry of a failed step or job (the one exception is a full disk, `retry_on_disk` above): several commands in one environment are `steps` or one script called from `command`. A top-level `[defaults]` table may hold `prelude = "..."`: its text and a newline are put before the `command` of every profile and step (a platform override and a variant too), so a block that every command repeats (a `set -e`, a few `export` lines) is written once; write it for the shell the commands run in (on Windows the lines of a multi-line command are run in turn under `cmd` by joining them with `&`, so a `set -e` or `export` line of a prelude means nothing there and a prelude is best kept for commands that run in `sh`). An empty prelude changes nothing, and `profile check` shows the commands as they will run.

**Snippets.** A top-level `[snippet]` table gives a name to a piece of command text, and `{@name}` in a `command` (of a profile, a step, a zone variant, a variant or a platform override, and in `prelude`) is replaced by it when the file is read:

```toml
[snippet]
fetch = "git init -q . && git fetch -q --depth 1 https://github.com/acme/app.git {ref} && git checkout -q FETCH_HEAD &&"

[profile.lint]
zones = ["local", "remote"]
command = "cargo clippy"
timeout_s = 600
args.ref = { default = "main" }

[profile.lint.zone.remote]
command = "{@fetch} cargo clippy"
```

A name is letters, digits, `_` and `-`. A snippet has no conditions: which commands use it on which zone or OS is said by the zone blocks, variants and platform overrides. A placeholder inside a snippet (`{ref}`) is an argument of the profiles that use the snippet, and of no others. A reference to a snippet that the file does not declare makes the whole file unusable, and the error names the profile and the snippet; a `{@name}` inside a snippet (a snippet cannot use a snippet) does the same even when nobody uses that snippet, and the error names the snippet. Any other text that starts with `{@` stays as written (a PowerShell `{@(1)}` or `{@{a=1}}`), and a snippet nobody uses is fine. A command must not be empty after the replacement. `profile check` shows the commands with the snippets in place. The hub reads the profiles file, so the hub and the machine of the command line need a release newer than 0.41.0: an older one ignores `[snippet]` and runs `{@name}` as written.

**Full run and narrow runs.** A profile that runs everything (`rust-unit`) declares constant values found empirically (the peaks and the duration in `history`, plus a small margin). A profile with arguments for one test or one package (`rust-test`) declares no `timeout_s`, `mem_mb` or `cpu` and names the full one with `full = "rust-unit"`; every run of it brings `--timeout`, `--mem` and `--cpu` for its own load (the minimum the task needs with a small margin; the first run with no history takes the values of the profile named by `full` as the upper bound). `profile check` prints the flags a run must bring and warns about a profile that leaves values to the run and has no `full`. Orders from GitHub Actions bring no flags, so their profile declares everything.

**The client's directory.** In the zone `local` a job runs in the live working directory of the client, not on a snapshot: any edit of the files while the job runs reaches it (a `bash` script edited under a running job fails with a `syntax error` that the file does not contain). Do not touch the files of a long run in progress. Two orders from one directory run in parallel when two runners are free; if they would get in each other's way there (a shared build directory, generated files), set `exclusive_dir = true` in the profile: such orders run one at a time in `local` and `shared`, whichever profiles they come from, and they wait only for each other. An order of another directory (another worktree), an order of a profile without the key and a runner in `lan` or `remote` are not affected. The broker holds the directory, so this works among the orders of one broker (a machine has one broker): orders of one directory that go to two different brokers do not wait for each other. The waiting order says `the directory is held by job <id>` in `status` and `explain`. The hub and the broker need 0.39.0: a hub that sends the order to an older broker with a runner in that directory prints a warning that the directory is not held. In `shared` the runner sees the same directory through the shared disk. In `lan` and `remote` the runner works in a folder of the job, which it removes at the end, and the steps of the zone bring the code.

**The `ref` argument.** `--arg ref=<ref>` is a convention, not a field of an order: localrunner does not parse, resolve or check it, and an order has no branch of its own. It is an ordinary profile argument like any other, so what it means is written in the steps of the profile. On a runner of the zone `remote` or `lan` a step fetches it (`git fetch origin {ref}`; a short hash is not found by `git fetch`, a full 40-character hash or a branch name is needed). On a runner of the zone `local` the job works in the live directory of the client, which is not moved to `ref`: if the run must be sure that the directory is at the commit, a first step of the profile compares `git rev-parse HEAD` with `{ref}`. `ref` as a name has no special meaning for the daemon: any other name works the same.

**An agent in a non-interactive Windows session.** On Windows a process started from a non-interactive session of the user (a service, a scheduled task, an agent whose whole session was started that way) and every process it starts, `cmd.exe`, `whoami.exe` and `localrunner.exe` among them, can end at once with the error `0xC0000142` (`STATUS_DLL_INIT_FAILED`) and no output. Measured with `codex exec` started from such a session: the same code is returned by every command it runs, so `localrunner submit` does not fail on its own. The binary cannot print a message there, because it never gets to run. Start the agent from an interactive session of the user (a terminal opened by the person), or let a session that has one submit the orders.

**PowerShell steps.** End a step that runs a program with `exit ($LASTEXITCODE ?? 1)`: `exit $LASTEXITCODE` exits 0 when the variable is unset and shows a failed step as green. `-Name=$var` is not expanded in pwsh arguments; write `('-Name=' + $var)`. Every order in `status --json` and `wait --json` carries a boolean `finished`, true once the state is `passed`, `failed`, `timeout`, `cancelled` or `lost` and the order does not go on elsewhere.

### Hub values of a profile

The owner of a hub can set the resources of a repository profile without changing the repository: `timeout_s`, `mem_mb`, `cpu`, `disk_mb`, and nothing else.

```sh
localrunner profile list                                  # the profiles of this project with the values in force
localrunner profile set build --mem 12g --timeout 3600    # hub values for one profile
localrunner profile unset build mem_mb                    # back to the repository value
localrunner profile forget --project owner/repo           # drop the project from the list of the hub, with its hub values
```

The values live in one TOML file per project in the folder `profiles` of the hub state directory (or `profiles_dir`, an absolute path set at the top level of `hub-policy.toml`, before `[brokers]`); editing the file by hand works as well:

```toml
project = "owner/repo"

[profile.build]
mem_mb = 12288
cpu = 4
timeout_s = 3600
disk_mb = 20000
```

The project is the origin name `owner/repo`; without an origin, the full path of the main repository folder (worktrees share it); without git, the folder of the profiles file. A hub value wins over the profile, its `platform.<OS>` override and the memory and CPU of single steps; `--timeout`, `--mem` and `--cpu` of a run work over it as over a repository value, and runner limits stay as they are. The job card and `explain` list what was applied as `hub values`. The **Profiles** tab of the live dashboard reads the profiles from the main folder of the repository, also after a call from a worktree, and names that folder beside the list of projects (without git: the folder of the profiles file); `profile list` and `profile show` read the worktree they run in. The tab shows the name, the resources, the zones and the tags, with a filter for each of them (a number, a range such as `1024..4096`, `1024..` or `..4096`, or `-` for no value; `mem_mb` and `disk_mb` also take a unit, as `--mem` does: `4g`, `512m`, `1g..`; the filters work together, `Reset filters` clears them), and edits the resources: click a resource (the framed values with ✎), type, press Enter or `✓`; `✕`, Esc or a click elsewhere cancels; `×` returns the repository value. A click on a name opens the card of the profile. **Details** has the sections `Description` and `Requested`, the latter with the source of each value. **Commands** lists the arguments and then every block of commands with the zones, the OS and the other conditions of the runners it really serves (a variant takes its runners away from the common commands), and its steps. **Runners** judges every runner of every broker now, as the job card does, without asking for arguments: a note names the values that every run brings itself (`--mem`, `--cpu`, `--timeout`), and a broker that has not answered yet is named. **History** lists the finished runs of this profile of this project over all brokers, newest first, with the paging and the job cards of the History tab (in the CLI: `history --all --project P --profile X`). Without an origin the runs are found by the name of the folder, so projects in folders of the same name are not told apart; a broker that shows the orders of others in summary gives only your own runs.

#### Formulas for the speed of a runner

A slower core needs a longer timeout or more threads, and the repository cannot know the machines of its users. So `timeout_s` and `cpu` of a hub value may be a formula of `speed`:

```sh
localrunner profile set rust-unit --timeout "200 + 400 / speed"
localrunner profile set rust-unit --cpu "2 / speed"
```

`speed` is how fast one core of a runner is compared with the machine of the hub, which is `1.0`: `0.5` is half as fast. A formula holds numbers, `+ - * /`, parentheses and `speed`, at most 200 characters; the result is rounded up and is at least 1. Anything else is refused: `--<key>: "<text>" is not a number or a formula (<why>); a formula has numbers, + - * /, parentheses and speed`. Formulas exist for these two keys of a hub value only, not in the profiles file and not in the flags of `submit`.

Nothing is measured on its own: every runner counts as `1.0` until you ask for a measurement. `localrunner runner speed --measure` (or the button `Measure` of the **Nodes** tab of the dashboard) queues a measurement of one core of this machine and of the runners of every broker of the hub, and returns at once. On each broker the measurement is a service job of its own queue: it goes ahead of all waiting orders, interrupts nothing that runs, starts when the running jobs and held slots have ended, takes the whole pool (nothing else starts until it is done) and measures the runners of the broker one after another with a short built-in test (no disk, no other programs). `localrunner status` and the dashboard show it as the job `speed-measurement`, and `localrunner cancel speed-measurement` drops it; a second request adds no second job, only the nodes the first one lacks. The broker keeps the request in memory: a restart drops it. A job that submits another order to the same broker and waits for it cannot get it until the measurement is done, and the measurement waits for that job, so both stand until a timeout or a cancel. The hub keeps the results across restarts and upgrades, and each value appears when its node gets its turn. The command prints a table:

```
RUNNER          MEASURED         OWN  SPEED
far:box-1       0.80, waiting    -    0.80
far:box-2       -                1.10 1.10
local:laptop    this machine     -    1.0
```

`MEASURED` is the measured value, followed by `, waiting` while a new measurement of it is queued or running (the value shown still applies; `waiting` alone when there is none yet), `stale` when another version of the test measured it (it is not applied), `-` when there is none (it counts as `1.0`). A measured value is rounded to tenths and is at least `0.1` (`0.93` becomes `0.9`); a value of your own is kept as you type it, up to three decimals. The speed shown is the one the formulas use. An earlier measured value stays until a new one arrives: a cancelled or failed measurement, and a runner or a broker that does not answer, erase nothing. An offline runner, a runner older than the measurement and a broker older than queued measurements get no job, and a warning names each. Own values are never reset. The runners of this machine are the unit: they are always `1.0` and take no value of their own. A runner is of this machine when it belongs to the broker of this machine and does not connect from another one; a runner allowed from another machine (`policy allow-remote-runner`) is measured and takes an own value like any other. For any other runner you can set your own value, which replaces the measured one and is not reset by a later measurement:

```sh
localrunner runner speed main:box 0.5     # speed of main:box set to 0.5
localrunner runner speed main:box --clear # the own value is removed
```

The column `SPEED` of `runners` shows the speed that applies: `1.0`, `0.5 set` for an own value, `-` when there is none. The values are kept in `runner-speeds.toml` of the hub state directory (the tables `own` and `measured`). A file that cannot be read is logged as `speeds of runners are not used: the file cannot be read`.

The values are computed for each runner, also when an order moves to another one. The `timeout_s` of the steps is scaled in the proportion of the job timeout and never exceeds it. `--timeout` and `--cpu` of a run replace the formula of that key: the value is then the same on every runner (`--timeout` still only lowers the value at speed 1). A runner whose computed values exceed its limits does not suit the order, and `explain` and `profile check` say why with the speed (`needs a timeout of 1000 s, the runner ceiling is 800 s (speed 0.5)`, `the timeout ceiling is 900 s, 1000 needed (speed 0.5)`, `needs 4 CPU, the pool maximum is 3 (speed 0.5)`). A runner that suits reads `fits, speed 0.5, timeout 1000 s, cpu 4`, `history show` has the row `ran with` with the values of the run, and the **Runners** tab of a profile in the dashboard shows the zone, the speed, `timeout_s`, `cpu`, the verdict and the reason of each runner. `profile list` and `profile show --origin` show a formula with its value at speed 1 (`200 + 400 / speed = 600`), and the dashboard edits it in the same cell as a number. `submit --dry-run` shows the values at speed 1. A broker older than formulas gets the values of speed 1 with the warning `broker <broker> is older than speed formulas: runners there get the values of speed 1; upgrade localrunner on its machine`. A hub of an older version cannot read a file of hub values that has a formula and refuses the orders of that project.

`profile forget --project P` and the button `Remove project` of the tab remove a project from the list, for example a throwaway folder. The confirmation names the project, the hub values that are deleted with it and their file; the files of the project are not touched, and the project is listed again, without hub values, when the hub is next called from it. The hub must run and be newer than 0.41.0: an older one is named (`restart the hub`) and nothing is deleted. When a file with hub values cannot be deleted, the error names the files that are deleted and those still in force. A removal that was interrupted can leave a file `<name>.toml.forgotten`, which nothing reads and no later removal overwrites: `localrunner doctor` names it and says how to restore it.

## Logging

`logging.toml` in the state directory of each role. Without the file a rotated JSON file is written. Apply without a restart: `localrunner logging reload`. The hub logs when a broker leaves its list (`broker left the hub's list`, with the reason and how long it had been connected) or refuses it, and the broker logs when a runner joins the pool, comes back from `stale` or `offline`, leaves it (`runner left the pool`, with the reason: it said bye, the connection closed, or a new registration replaced it) or is removed with its owner key.

```toml
[logging]
level = "info"

[[sink]]
kind       = "file"
path       = "logs/daemon.log"
rotate_mb  = 50
keep_days  = 14
keep_files = 10

[[sink]]
kind = "console"       # foreground only
```

The `otlp` sink (`endpoint`, `ca_file`, `enabled`) is off by default: it is the only thing that can send data away from the machine. Everything secret is declared as a secret. In the output of jobs localrunner masks the exact values of declared secrets and nothing else (`log`, `run`, `wait`, `status`, the dashboard and the HTML snapshot): no field name (`key:`, `token=`) and no shape of a value (`Bearer`, a password in a URL, a PEM block, a join code) hides anything there, and localrunner is not responsible for a secret that was not declared. Values of `[job_env]` are not secrets and are not masked. The structured logs of the roles also mask join codes, tokens and values under sensitive names. Masking is exact and job-wide: the exact value of every secret of a job is replaced with `***` in the output of all its steps, with no minimum length, so a short or common value (`true`, `1`, `K`) would also damage ordinary output; use long random values for secrets.

## Changing settings

Every setting of `policy.toml`, `hub-policy.toml`, `runner.toml` and `logging.toml` can be changed with a command on the machine whose file it is. The command finds the file the role really reads (the broker service copy when the broker is an OS service, the file a runner was started with or its own copy), keeps comments, order and line endings, checks the result with the role's own parser, prints the diff, writes a backup `<name>.bak-<UTC time>` and the new file atomically, and reloads the running role. A command that changes nothing leaves the file as it is, byte for byte.

```
localrunner config show runner:box                      # the path and the text of the file runner box reads
localrunner config get broker queue.strategy
localrunner config set broker queue.strategy fair-share --dry-run   # show the diff, write nothing
localrunner config set runner:box cpu 4                 # only runner box
localrunner config set runner-template cpu 4            # every runner without an own copy
localrunner config set hub outbox.ttl_hours 48
localrunner config set logging logging.level debug      # every role of the installation rereads logging.toml
localrunner secret set box CARGO_TOKEN < token.txt       # a runner secret: the value in a private file, [secret.CARGO_TOKEN] points at it
localrunner secret list box                              # the secrets each runner reports, of every broker, with the source kind and whether it gives a value (never the value) and the time it checked; --broker B keeps the runners of that broker (an unknown broker is an error); a runner that does not answer is shown as not responding
localrunner config unset runner:box limits.enforce      # back to the default
localrunner policy allow-secret signing_key --label ci  # also remove-secret, allow-service, remove-service
localrunner policy add-local-user ci-agent --label ci   # also remove-local-user
localrunner policy add-shared main-laptop docker-1      # also remove-shared
localrunner policy allow-remote-runner box-2            # also remove-remote-runner
localrunner policy add-broker-rule heavy --when '{ mem_mb = { ge = 16384 } }' --order linux-box   # hub-policy.toml; also remove-broker-rule
localrunner policy add-runner-rule big-box --when '{ profile = "rust-unit" }' --runners box-big   # policy.toml; also remove-runner-rule
```

- Targets: `broker` (`policy.toml`), `hub` (`hub-policy.toml`), `runner:<name>` (`runner.toml` of that runner), `runner-template` (the template `runner.toml` of all runners without an own copy), `logging` (`logging.toml`). For a runner that reads the template, `config set|unset runner:<name>` and `secret set|remove <name>` create its own copy and change only it, also when the template already has the value (in a container with a mounted `runner.toml` they change the mounted file, which the runner reads directly). A name this installation has no runner for is refused; before the first start only the name the first runner gets is accepted. A runner started with `--config <file>` has that file changed, and when it cannot be read the command fails and names it; `--restart` starts the runner with the same file, while `localrunner up` starts it without and warns. The type of an existing key wins; a new value is read as TOML (`5`, `true`, `["a", "b"]`), otherwise as a string; `--string` forces a string. A value the role refuses, or a new unknown key in `runner.toml`, leaves the file untouched.
- A file that needs administrator rights (the broker service file) is written by the same command run once again elevated: one UAC prompt on Windows, `sudo` on Unix. The diff is shown before the prompt; a refused prompt writes nothing, and so does the elevated copy when the file changed while the prompt was open (exit code 76).
- A role that is not running is reported as `not running`: the file is written and the command exits 0. A role whose channel refuses your rights is a failure (exit 1) that says to run the command elevated. An edit of `runner-template` reloads every runner that reads the template; a `logging` edit does not reload a broker that runs as the OS service (it reads its own `logging.toml`). A repeated `policy allow-*` or `add-*` prints `already present` and exits 0.
- Policy, hub policy and logging apply on reload, `[listen]`, `[networks]` and `[[shared]]` included: a moved `[listen]` keeps established connections, but a joined machine that reconnects later dials the address it saved at the join, so join it again. In `runner.toml`, `allow_elevated` applies at the next start of the runner (a runner checks it only when it starts); `name`, the state directory, `allow_same_user_as_broker`, `[service.*]`, `[secret.*]` and the broker address are named by the runner as `needs a restart`. The command prints the restart command and never restarts by itself; `--restart` runs it (the role's connections drop).
- `allow_elevated = true` and `allow_same_user_as_broker = true` print a `widens privileges` line instead of asking for a confirmation.
- An order refused for a secret or a service names the file, the label and the fix: `secret signing_key is not allowed for label agent in <path>; to allow it: localrunner policy allow-secret signing_key --label agent`. An allow entry with `label = ""` matches only clients whose label is empty (local owners without a `[[local_user]]` entry, members joined with an empty label), never a labelled client, and `policy check` warns about such an entry. When no entry has the label of the client, the refusal also lists the labels that have entries. An order rejected by several brokers names the reason of each: `broker lan-a: <reason>; broker lan-b: <reason>`.

## Autostart, stop, update, uninstall

```
localrunner autostart status [hub|broker|runner|all] [--json]
localrunner autostart on [hub|broker|runner|all] [--dry-run]
localrunner autostart on runner <name>
localrunner autostart on|off runner <name> --service [--dry-run]
localrunner autostart off [...]
localrunner down [names | all] [--drain | --cancel [--yes]] [--wait [--wait-timeout 90s]]
localrunner restart <runners> [--wait-timeout 90s]
localrunner uninstall [--purge] [--yes] [--dry-run]
```

- Autostart is off by default. It runs as the user who enabled it: a scheduler task on Windows, a systemd user unit on Linux, a LaunchAgent on macOS. `autostart on` without a role enables only the hub and the runners; `autostart on broker` (or `all`) is the same as `broker install-service` and needs administrator rights (sudo). `autostart on` for several roles (`all`, or none named) does the user part without them and prints what is left for an administrator; `--dry-run` marks the steps that need those rights.
- `autostart status` reads the OS and changes nothing (no administrator rights): per role and runner it says `on (starts at user login)`, `on (OS service, running|stopped)`, `on (system unit <unit>, running|stopped; not installed by localrunner)` or `off`; `--json` prints the same as a list of `{role, name, kind, on, running}`, with `unit` for the kind `unit`.
- On Linux an enabled system unit named `al-localrunner-hub.service`, `al-localrunner-runner-<name>.service` or `al-localrunner-runner.service` that localrunner did not install (written by a deployment tool, for example) counts as autostart of that role. `autostart on hub` and `autostart on runner <name>` are then refused and name the unit, `autostart on` for several roles skips that one, `autostart off` leaves the unit enabled and names it, and `doctor` reports it for a runner, with a warning when the unit is enabled until the next reboot only (`enabled-runtime`).
- `restart <runners>` drains the named runners (`runner` for every runner), waits for their jobs to end without a time limit unless `--wait-timeout` is given, and then starts the same runners again with `up`; a runner that did not stop in time is not started a second time and the code is 1, while the runners that did stop are started. A runner installed as an OS service is drained the same way (a Windows service too) and started through the service manager, also when it was already stopped. That needs administrator rights, asked before anything stops (one UAC or `sudo` prompt); with `--no-elevate`, without a terminal or after a refusal nothing is stopped, the command says `runner <name>: installed as the OS service <service>; restart needs administrator rights, nothing was stopped; run: <command>` and exits 1. The same happens when the state of a service cannot be read. A service counts as started again only when its runner has reported to the broker, within 300 s. It takes runners only: a hub and a broker are stopped and started with `down` and `up`.
- The hub, a broker and a runner write to their log who stopped them (component `stop`): `stopped by localrunner <command> (user <user>, pid <pid>, directory <dir>)` for `down`, `restart`, `upgrade`, `uninstall` and `runner delete`, `stopped by signal SIGTERM` (`SIGINT`, `Ctrl+C`), `stopped by the service manager`, `stopped: Windows is shutting down`, `stopped: the user logs off`, `stopped: the console was closed`, `stopped: the IPC listener closed` (hub). A command of an older version is named without its details. Each role keeps a mark while it runs; when a run ended without an orderly stop, `up`, `status` (also with no hub) and the next start say `<role>: the previous run ended unexpectedly (pid <pid>, started <time>); see <dir>/logs`, with `; the machine was restarted since` after a reboot (`status --json`: `unexpected_end`).
- `down --wait` also holds the hub: without `--cancel` it first waits until the hub has no running or waiting order, and the runners it stopped are waited for until they exit. There is no time limit, because a runner drains for as long as its job runs; only an explicit `--wait-timeout` sets one, and when it passes with orders left nothing is stopped and the code is 1.
- The hub and runners start at user login (`autostart on` says "starts at user login"): they stop at logout and do not start after a reboot until someone logs in, and `doctor` warns about it. A runner that must keep running becomes an OS service with `autostart on runner <name> --service` (administrator rights; without them the command prints the exact line to run, `--dry-run` needs none): a Windows service `AlLocalRunner-<name>` under the virtual account `NT SERVICE\AlLocalRunner-<name>`, a systemd system unit `al-localrunner-runner-<name>.service` under your user (with `Delegate=yes`, so that `limit` holds job memory without a user manager; a unit written by an earlier version lacks it: run `autostart off runner <name> --service`, then `on` again), or a LaunchDaemon `com.al-localrunner.runner-<name>` under your user. Never root or `SYSTEM`. The `ci` runner and runners that need a desktop session (an emulator, a simulator, graphics) are refused. The runner must exist in your installation and must not also start at login (remove that first with `autostart off runner <name>`). On Windows only a runner joined to a broker with its own key (`runner join`) can be a service, and only for the user that key belongs to (another administrator is refused): the service account becomes the only user of that key (the Administrators group owns it, which both the service and your own login accept, so no step needs the restore privilege) until `autostart off`, which gives it back to the user the service was installed for and checks it; if that fails, the command prints the `takeown`/`icacls` commands to run as administrator. A runner that reaches the broker over your local channel is refused; the refusal and `doctor` name the steps (`localrunner broker add --runners 1`, `localrunner runner join <address> --name <name>`, then `autostart on runner <name> --service`), and `doctor` does not recommend the service for such a runner until it is joined. The service account does not have your PATH or the tools installed for your user only, so jobs see only tools installed for all users. `down` drains a service runner on every OS, with or without its name, over its control channel (on Windows the channel admits the user the service was installed for): its job ends, it takes no new one and the service stays stopped until an administrator starts it, and `down --wait` returns only when the service manager says the service has stopped. A service started by an older version or installed by another user cannot be reached, and `down` prints the command that stops it, which does not drain. A systemd unit with `Restart=always` starts the runner again after the drain: `down` and `doctor` warn about it, and `down --wait` ends with code 1 when the new process shows. On Windows `reload` does not reach the service, and on every OS `up` does not start a second copy: they print the command to stop or restart it as administrator (`Stop-Service`/`Restart-Service AlLocalRunner-<name>`, `sudo systemctl stop|restart al-localrunner-runner-<name>`). `upgrade` replaces the binary and starts the service again itself: before anything is stopped it asks one question, in your terminal, about administrator rights for all runner services (and for the broker service update), after the replacement restarts them (the UAC or `sudo` prompt comes right after the question and covers both), and that step names each service it restarted, once. A service that runs a job is waited for like any other runner: the plan names the job, the service drains, and it starts again only after the job has ended and the binary is replaced. A service is left alone, neither stopped nor restarted, when it does not answer whether it runs a job or the service manager does not tell its state or whether the service exists (the plan gives the reason; on Windows its control channel admits the user the service was installed for since the version after 0.41.0, so a service started by an older version is left alone once), and when its start would not be allowed: with `--no-elevate`, without a terminal and without `--yes`, or on a no. It then keeps running the old version, the summary names it with the command that restarts it, for an administrator to run when its jobs have ended, and `upgrade` exits 2. The service counts as finished only when the service manager says that it has stopped: when its control channel is lost during the wait, `upgrade` says so and goes on waiting. A service that was stopped before the upgrade stays stopped: the plan and the summary name it with the command that starts it, and the exit code does not change. A service whose start failed ends the upgrade with exit code 1: the result line is `fail`, and a line of the summary names the stopped service and the command that starts it. When the upgrade is given up during the wait (`--wait-timeout`, Ctrl+C), a service that has already left is started again, and one that still drains is named with that command, since it stops when its job ends. A stop through the service manager ends running jobs at once, without the drain of `down`. After changing the binary or the state directory, run `autostart on ... --service` again and restart the service. On Windows `on` and `off` touch only a service this installation registered (same program path, runner, state directory and account), `on` checks that the service keeps running for a few seconds (otherwise it names `runner/<name>/logs/service.log` and fails), and `off` waits for the service to stop before it gives the key back. A failed re-run never removes an existing service. The Windows service account gets modify rights only on its own `runner/<name>` directory, on its job root `%ProgramData%\Al.LocalRunner.Jobs\<name>` (the jobs' workspace, caches and temporary files, started with `runner run --job-root`; closed to everyone but the service account, the Administrators group, `SYSTEM` and the installing user, inside the parent `%ProgramData%\Al.LocalRunner.Jobs`, which the Administrators group owns and ordinary users may only read and traverse (the install refuses a parent or job root that is a link or junction; a path swapped after that check is outside what the installer guards); `autostart off` takes the right back and leaves the directory) and on `disk-reservations/`, and read rights on `machine-id`, the configuration and the binary directory: not on the broker database, the hub, `policy.toml`, the keys or other runners. It reaches the network as the computer account (`DOMAIN\HOST$` on a domain-joined machine), so its jobs can use what network shares grant to this computer; keep the login autostart where that is not acceptable. Before the rights are asked for, and in `--dry-run`, `autostart on ... --service` prints these notes (no user `PATH`, the computer account on the network, stopping without a drain) together with the checks of `runner.toml`: an `[secret.*] from = "env:NAME"` secret (the service does not see the variables of your shell or user) and a `docker` tag (the service account may not reach the Docker engine). A service does not see your environment, so a secret of such a runner is `from = "file:/absolute/path"` (`config set runner:<name> secret.<NAME>.from file:/path`): the file holds the value (one trailing line break is dropped) and should be readable only by the service account; `autostart on ... --service` gives the Windows service account read access to it (as for the key; `off` takes it back) and warns about an `env:` secret, a missing file and, on Linux and macOS, a file other users can read. `autostart off runner <name> --service` removes the service and keeps the runner's state.
- `up [NAMES]` takes the same names as `down`: a runner of this installation (`localrunner up <name>`, also as `local:<name>` as `runners` prints it), `runner` (every runner), `hub` or `broker`; `up runner` starts every stopped runner of the installation, including ones stopped on purpose, so name the one you mean. With no name `up` starts the roles that `init` created. An unknown name is an error that lists the names of this installation.
- `down` by default (`--drain`) waits for current jobs; `--cancel` cancels them and waits for the runners no longer than 30 seconds. A runner with no job leaves within 10 seconds of the stop even when its broker does not answer; a running job (with `--drain`) or services that are still stopping can take longer. What it could not deliver stays in its outbox for its next start. The broker stops after the runners.
- A runner is `online` while its broker heard a heartbeat within 22.5 seconds (one and a half 15-second intervals), `stale` while it is connected but a heartbeat is overdue (it gets no new orders; `runners` shows `stale (silent N s)`, `--json` has `liveness` and `silent_for_s`), and `offline` after 45 seconds of silence or without a connection. The `runner_online` metric is 1 only while the runner is online. `--cancel` (like `cancel --mine`) asks for confirmation, and only the word `yes` agrees (as for `runner remove`, `client remove` and `uninstall --purge`); without a terminal (scripts, agents) it needs `--yes`.
- Update: `localrunner upgrade [--version X.Y.Z]` from the installed binary. It downloads the release archive, `SHA256SUMS` and `SHA256SUMS.sig` for this platform and checks the signature and the SHA-256 itself, against public keys built into the binary; on any mismatch nothing is installed. `--offline ARCHIVE` takes the files from a folder instead of the network; `install.sh --upgrade` (or `install.ps1 --upgrade`) stays for the first installation and for a machine without a working binary. `upgrade` prints the installed and the new version, the running jobs, the waiting orders and the runners of other machines that are not on that version yet, with their versions (unmanaged runners have nothing to upgrade and are never listed), and asks (`[y/N]`; with running jobs `[w/c/N]`: `w` waits for them to finish, `c` cancels them, anything else aborts; with `--cancel` the word `yes` is asked for). It writes `upgrade.lock`, stops the runners first (they finish their jobs, or with `--cancel` cancel them and exit within 30 s), then the hub and a broker started by hand, replaces the installed binary (the old one is renamed aside), updates the broker service when there is one, and starts the same roles again. `broker install-service` writes the state directory of the installing installation into the service definition (systemd unit, launchd plist, display name of the Windows service). When that is another directory, `upgrade` says in one line `a broker service of another installation exists; update it there` and asks and warns nothing about the service. A definition that names no installation (a service installed by an earlier version) counts as your own; running `broker install-service` again from the owning installation names it. While it runs, `localrunner up` refuses to start the runners of this installation and names the upgrade (`status` shows the same line): if `up` says an upgrade runs, do not repeat it, wait. Orders waiting on the machine stay queued and run after the upgrade. `upgrade --dry-run` shows the plan; `--yes` skips the question and, with running jobs, waits for them (`--yes --cancel` cancels them); the first waiting line says that new jobs are not taken while `upgrade` waits, then it prints one line (`waiting for 1 job, running 12 min; still draining: box`, with the runners that still answer) when the running jobs change and once a minute (without a terminal also `waiting for the running jobs (N s)` every five seconds), and when the jobs are gone but a runner still answers (it runs its cleanup hooks, hands the result to the broker and stops its services first) it says so and names the runner; `--wait-timeout DURATION` (`90s`, `15m`, `2h`; no limit by default) ends the wait as Ctrl+C does: nothing is replaced, and the message says what to do next (run `upgrade` again later); Ctrl+C while waiting replaces nothing; an older binary is refused. The same by hand: `down`, replace the binary, `up`. Database schemas are upgraded at start with a backup; rolling back to an older version is not supported. The broker database is at schema 7: the order has no `branch` field (a copy `broker.db.bak-6` is kept; name the code a run takes with `--arg ref=<ref>`; a `branch` key of an older peer is ignored). When the major protocol version changes, upgrade the broker, the hubs and the runners of other machines in the same window; every machine is upgraded the same way, one by one. A runner OS service that starts the runner again after the drain (a systemd unit with `Restart=always`) does not hold the wait: a new process that is known to run no job (every broker was read and none lists one on it) means that the drained one has left; it takes no new job and is restarted after the replacement. While that is not known, `upgrade` says so, waits and neither drains the new process nor restarts the service. Right before the restart it looks again: a restarted service whose new process has taken a job since (or whose jobs cannot be read) is waited for; Ctrl+C then leaves it running and `upgrade` prints `sudo <bin> runner restart-service <name>` (exit code 1). A broker service of this machine that `upgrade` does not update (it belongs to another installation) and that is not on the new version is named in the plan and in the summary with its version and the command that updates it; the exit code does not change. Without `--dir`, `upgrade` and `uninstall` take the directory of the binary from the runner OS services of this state directory and print it; services in several directories, or in another one than the installation the running binary belongs to (the default directory or one on `PATH`), are refused with a message that names `--dir`.
- Reload without a restart: `localrunner reload [--role runner|hub|broker] [name]` makes running roles reread their files: a runner `runner.toml` (tags, platforms, programs, limits, job environment; the next job and the capabilities the broker sees follow the new file, a running job keeps what it started with), the hub `hub-policy.toml`, the broker `policy.toml`. A bad file is refused and the role keeps what it had. Settings that need a restart (`name`, the state directory, `allow_elevated`, `allow_same_user_as_broker`, `[service.*]`, `[secret.*]`, the broker address) are named as `needs a restart: <setting>`. `status` and `doctor` warn when a runner runs with an older `runner.toml` than the file on disk.

### Updating the broker service

The broker as an OS service keeps its own copy of the binary (Windows: `%ProgramFiles%\Al.LocalRunner\localrunner.exe`; Linux and macOS: `/usr/local/libexec/al-localrunner/localrunner`), and `upgrade` updates it while its roles are stopped. Replacing it needs administrator rights, and an ordinary terminal is enough: run `localrunner broker update-service --dry-run` from the new binary to see the plan, then `localrunner broker update-service`. The command says what it will do with the rights and asks; on a yes it re-runs only that step elevated (a UAC prompt on Windows, `sudo` on Linux and macOS) and prints its output and exit code in your terminal. `localrunner upgrade` runs the same step after it has replaced the binary and before it starts the roles, when the broker runs as a service, with the rights it asked for before it stopped anything (`--yes` agrees to the prompt, also without a terminal). Nothing is elevated without a terminal, on a no, with `--dry-run`, or with the global `--no-elevate`: then the command prints the exact line to run (on Windows a PowerShell `Start-Process -Verb RunAs` line, elsewhere `sudo <path> broker update-service`) and exits with 1. The same applies to `broker install-service`, `autostart on|off broker` and `autostart ... runner <name> --service`; `runner list` and `client list` ask only when the OS refused them the admin channel of the broker; `doctor --elevate` also reads the `policy.toml` and the `broker.db` of the broker service (without the flag `doctor` never asks for rights); on Linux and macOS a `doctor` run by root with the printed `--state-dir` and `--config-dir` checks the installation of the user who owns that state directory, not root's. It stops the service, copies the binary over the service file, starts the service and prints `service: old -> new`; it returns 0 only when the service runs the new version. The registration, the state and the keys stay. By hand the same is: stop the service (`AlLocalRunnerBroker` on Windows, `al-localrunner-broker` on Linux), copy the new binary over that file, start the service.
- `uninstall` stops the roles and removes autostart, the service, the binary and the PATH entry. Keys and history stay; `--purge` removes the state too, after confirmation. `uninstall` takes back the job hooks of the registrations that call the binary it removes: the two lines leave `<runner-dir>/.env` and both scripts become stubs that do nothing and succeed, also with `--purge` (a running Actions runner read `.env` at start and keeps calling them until it is restarted). `uninstall` also releases the slot such a runner holds before it stops the roles (the job goes on, uncounted), so no held slot outlives the hooks. A release the broker does not confirm while `broker.db` holds the slot (or cannot be read) is a refusal: nothing is removed, exit code 1; start the broker with `localrunner up` and run `uninstall` again, or wait for the TTL of the slot. The refusal also names the runners whose slots were already released before it: their jobs are no longer counted. When the hooks of a registration cannot be written (they belong to another OS user), nothing is removed, exit code 1, and the message names the runner and the `unmanaged remove` command. When the registrations cannot be listed at all (no hub answers and the broker database cannot be read), nothing is removed either: the message gives the command that starts the hub. `--dry-run` names the registrations.

## Troubleshooting

| Problem | What to do |
|---|---|
| unclear what is wrong with a node | `localrunner doctor` (`--json`; code 1 if there is a `fail`) |
| an order does not start | `localrunner explain <job>`: the reason and the rule that fired |
| no suitable runner | the answer names the difference between the order and the runners; `localrunner runners` |
| a setting in `runner.toml` has no effect | a misspelled key or section is not an error: it is printed as a warning at start and by `localrunner doctor`; the section `[workspace]`, which 0.7.0 dropped, is read without an error and reported as `deprecated since 0.7.0, remove it` |
| a runner does not start | the message names the reason: no `[env] path`, run as root, runner under the broker's user |
| the hub does not see the broker | `localrunner brokers`; check `[listen]`, `[networks]` and the port |
| `broker add`: "admin channel is not reachable ... access denied" | run it as an administrator (Windows service) or as the broker's OS user; hand the code over with `--code-file` |
| the join code is rejected | it lives 1 hour and has a limited number of joins; issue a new one with `broker add` |

## Security

- The dashboard listens only on `127.0.0.1` and `::1`. The only things it changes are a cancellation and the [hub values](#hub-values-of-a-profile) of a profile. `localrunner dashboard` starts it in the background and prints the link (with a one-time token) on one line; a repeated call asks the running one for a fresh link through a per-user local channel (a named pipe or a Unix socket, never TCP). The token is printed to the terminal only and never logged. `upgrade` starts a running dashboard again and says so without repeating the link (the old one stops working with the hub); a page that cannot reconnect for a minute says "run `localrunner dashboard` for a new link".
- A member joins by a one-time code; the broker's certificate is pinned by the fingerprint from the code. After that a revocable member key works: `client remove`, `runner remove`.
- The broker never runs under a privileged account.
- Only whoever sits at the broker machine edits the policy; `policy reload` is accepted only over the local channel.
- `status --html` does not include logs without `--with-logs`.

## Plugin details

The plugin in `plugin/` wraps the commands into skills. The same `al-localrunner` plugin is described for both agents: `.claude-plugin/marketplace.json` for Claude Code, `.agents/plugins/marketplace.json` for Codex. The plugin only calls the `localrunner` binary.

### Claude Code

The installation scope is set by `--scope`:

| Scope | Where it is written | Who gets it |
|---|---|---|
| `project` | `.claude/settings.json` of the repository | everyone who works with this repository (the file is committed) |
| `local` | local repository settings, not committed | only you and only in this repository |
| `user` (default) | user settings | you, in every project |

From a local copy of the repository, give the path to the directory that holds `.claude-plugin/` instead of `alexpantiukhin/LocalRunner`. Removal:

```
claude plugin uninstall localrunner@al-localrunner --scope <scope>
claude plugin marketplace remove al-localrunner --scope <scope>
```

### Codex

Codex has no installation scopes: plugins and marketplaces are written to the user's `~/.codex/config.toml` and apply in every project. Project-level installation is not possible. The marketplace takes the plugin from the `main` branch. Check with `codex plugin list`. Removal:

```
codex plugin remove localrunner@al-localrunner
codex plugin marketplace remove al-localrunner
```

## Usage

Order of a typical session:

1. Put the task in the queue: `localrunner run [profile] --as label` (waits and returns the exit code) or `submit` (returns the job id at once). Profiles come from [`.localrunner/profiles.toml`](#project-profiles).
2. Follow it: `wait <job>` or `log <job> -f`; a script or an agent uses `wait <job> --json` and its exit code, not repeated reads of `status`.
3. If it waits: `explain <job>` says why; `status` shows the whole queue.
4. If the result no longer matters: `cancel <job> --as label` or `cancel --mine --as label [--yes]`.
5. Afterwards: `history`, `stats`, `dashboard`.

All commands:

| Command | Action |
|---|---|
| `submit [profile] --as label` | submit an order, print the id, return at once |
| `run [profile] --as label` | the same, but show the output and return the exit code |
| `wait <job>... [--as L] [--json] [--full]` | follow a job and end with its exit code; interrupting cancels nothing. One job prints the status line, the last 50 lines of its log and, when lines were left out, a hint on reading all of it; `--full` prints the whole log. Several jobs, or `--as L` alone (the active jobs of that label, else its last job), print one line per job when it ends (`<job-id> <profile> <state>`, the profile is `-` without `--as`), no log; the code is the first non-zero one. With ids, `--as` checks that they are jobs of that label. The exit codes are listed under the table |
| `log <job> [--as L] [--step name] [--tail N] [-f] [--grep TEXT \| --regex PATTERN] [--around N]` | the job log; its first line is `=== job <id> \| profile <name> \| args a=1 b=2 ===` with the values the run had, in the order the profile declares them, defaults included (a sensitive one is masked), and the last line of `--json` is `{job, broker, end: true, profile, args}`; `--grep` prints only the lines that contain the text and `--regex` only the lines the regular expression matches (`error\|failed`, `^test .* FAILED`; `(?i)` ignores case), with `--around N` lines of context; an invalid expression is an error; neither works with `-f` or `--full`; with either of them the first line is not printed, and the last line of `--json` still has `profile` and `args`; `--as` is accepted so a session can pass its label to every command, the label is not used; in the log lines only the values of declared secrets are masked | When a broker does not answer, the other brokers are still asked and the unreachable one is named in a `warn` line on standard error; `--broker` asks one broker only. `-f` follows the broker that holds the order and goes on at the next one when the order is given back; for an order this hub does not know (another client sent it) it waits up to 30 s for that next run, then ends with a `warn` line that says the order moved; without `-f` the log of a run that was given back is shown only when the order has no other.
| `cancel <job> --as label`, `cancel --mine --as label [--yes]`, `cancel <job> --force` | cancel; `--force` of one named job needs no `--as`; without `--as` the error names the label of the job (`the label of <job> is <label>`) when `status` would show it to you, else says the label is not shown or the job is unknown |
| `jobs --mine [--active] [--as label]` | your jobs, with the `started` and `finished` times (`-` while not yet reached) |
| `status`, `status <job>`, `explain <job>` | the queue (a waiting order names a typical wait next to the upper bound when the finished runs of the profiles ahead allow it) with the `stale` and `offline` runners, except those offline for more than 7 days, which are counted (`--json`: a `runners` array per broker and `long_offline_hidden`); a running job shows `last output 7.0s ago`, how long ago its log last received output (`last_output_ago_ms` in `--json`; absent before the first output, for a job whose fields you may not see, and from an older broker), so stalled output is seen without opening the log; one job with its record; why an order waits, how long it has waited for a runner to start it, and which job holds the slot; for an order that waits for capacity `explain` and `status` name the jobs that hold the runner (profile, label, how long they run of their timeout) and print "no later than N": the remaining timeouts of the running jobs ahead plus the full timeouts of the queued ones, an upper bound and not a forecast (several runners or parallel jobs make it shorter); jobs you may not see are summed and not named; for a waiting order `explain` prints blocks with the reason first: `why`, `queue ahead` (one line per job ahead, then the bound), `other brokers` (one line per broker: the runners that fit, or `does not fit`); `explain --verbose` adds the meaning of the bound, each runner of the other brokers with its reasons, the runners that do not suit the order, the profile labels, the priority and the rule and order of the brokers and of the runners that decided (`routing`, `runner order`); `explain --json` and `status <job>` keep the full text, and a broker of an earlier version gets the earlier one-paragraph view; `status <job> --json` is `{broker, job, text, detail, state, finished}`; `explain --json` and `status --json` carry the same in `detail`, and `status --json` carries the requested memory, CPU and tags in `requested` |
| `profile check [profile] [--label L] [--file path] [--arg NAME=VALUE]... [--zones LIST \| --max-zone ZONE] [--platform NAME] [--timeout S] [--mem SIZE] [--cpu N] [--json] [--strict] [--project P] [--repo-only]` | validates the profiles file (`--strict` makes a warning fail the check, exit 1, as an error does): a per-profile summary (steps or command, timeout, resources, platform mode "with platforms" or "no platforms", arguments, and for a command with an optional segment `{? ...}` the command expanded with every argument given (a sample value) and with none given), a warning for ignored top-level sections such as `[profiles.x]`, warnings about variants (one an earlier variant always hides, variants that can match the same runner, a variant no runner of this machine matches), exit 1 for zero profiles, a parse error or a broken profile (each one is named, the rest are still listed); before a run: for every secret of the profiles, the job variable it becomes, whether the policy lets the label request it (the label of your `[[local_user]]` entry, not `--as`; when `policy.toml` is not readable here, the broker of this machine answers for your own label, without telling the rest of the policy or any value; a broker or hub older than this, or `--label` naming another label, gives `policy: not checked`), whether a runner of this machine has a source for it; exit 1 if something would stop a run; with a hub it also judges each profile against the runners of the hub as they are now (the order `submit` would make is derived from the profile with the given `--arg` (a required argument without a value does not stop the check: the fit does not depend on it; a given value is validated and an unknown argument is an error), `--zones` or `--max-zone`, `--platform`, `--timeout`, `--mem` and `--cpu`, no order is created; a profile that lists several platforms is judged without `--platform` for each of them, and a runner that takes it on one of them fits, as on the `Runners` tab of the profile card), without a profile name each profile gets only the `--arg` values it declares (a name no profile declares is an error): every runner with `fits` or `does not fit` and the reasons, `runners` in `--json`; without a hub it says so in one line and checks against the local runners; the verdict is about the fit of a runner only, not about the acceptance rules of the broker (for example a client limited to named commands with zone steps or variants); `--timeout`, `--mem` and `--cpu` mean what they mean for `submit`, and a profile that leaves them to the run is not judged without them: it says `not checked: the run brings --timeout/--mem/--cpu` (`left_to_run` and `brokers: null` in `--json`), as `submit` would refuse the order. Without a profile name and without `--verbose` the text output is compact: one line per profile, `name    fits: runner, runner (N do not); zones local, shared` (`broker/runner` when several brokers answer), or `fits NOWHERE` with one line of reasons per runner; the secrets report keeps the errors and warnings only, each once with its profiles; without a hub a profile takes one summary line that ends with its zones; the full report above is for a named profile or `--verbose`, `--json` and the exit codes are the same either way; a slot of an unmanaged runner is not listed among the runners |
| `profile list [--project P] [--repo-only] [--profile TEXT] [--mem SIZES] [--cpu CORES] [--timeout SECONDS] [--disk SIZES] [--zone ZONE] [--tag TEXT] [--json]` | the profiles of the project as a table with the values in force, their arguments (`*` required) and the runners that fit (it waits for the brokers as long as `profile check` does and names on stderr the one it waits for); `8000 hub (4000)` is a hub value with the repository one in brackets; the filters work together: a number takes one value, a range (`1g..4g`, `1g..`, `..4g`) or `-` for a profile that sets none |
| `profile set <profile> [--mem SIZE] [--cpu N\|FORMULA] [--timeout S\|FORMULA] [--disk SIZE] [--project P]` / `profile unset <profile> [timeout_s\|mem_mb\|cpu\|disk_mb]... [--project P]` | set or drop [hub values](#hub-values-of-a-profile) of a profile |
| `runner speed --measure` / `runner speed <broker:runner> <value>` / `runner speed <broker:runner> --clear` | queue a measurement of the speed of one core of the runners, or set and remove your own value for a runner of another machine (`0.01` to `100`); see [Formulas for the speed of a runner](#formulas-for-the-speed-of-a-runner) |
| `profile forget --project P [--yes]` | (every `--project` of `profile` also takes the folder name `history` prints for a project without `origin`; several matches are listed and nothing is done) remove a project from the list of the hub with its [hub values](#hub-values-of-a-profile), after a confirmation that names them |
| `profile show <profile> [--file path] [--origin] [--project P] [--repo-only] [--json]` | the arguments of one profile, then its commands as a table (variant, zones, platforms, other conditions, steps) and the text of every step (`commands` in `--json`); `--origin` first prints each resource with its source, `repo` or `hub` |
| `status --recent [N\|DURATION]` | the orders that left the queue, with the end reason and who ended it |
| `history [--all]`, `history show <job>` | history with `QUEUED`, `STARTED` and `FINISHED` columns, and `ZONE` and `PRIORITY` of the run (kept with it when it is granted; `-` for a run granted by an older broker; the card adds `rule`, and `runner os`, the operating system of the runner that ran it, read from the runner record when shown, `-` if the runner was removed; `platform` stays what the order asked for); a runner local to another broker is shown as `<broker>:<name>`, not `local:<name>`; `--since` keeps the runs queued since a time, `--ran-since` and `--ran-until` keep the runs that were running in a window (started before its end, not finished before its start; a run still going counts); the `REASON` column says who cancelled a run and why | `--kind order|slot` selects orders or the holds of slots of unmanaged runners (a hold is a record `<name> (slot @<start in ms>)`, kept across a broker restart; both show by default). `history --json` is `{jobs, problems, limit, total, truncated}` with one entry per job: a move to another broker is a `moved_from` field of that entry, and `truncated` says the list was cut at `limit` out of `total`. `total` counts every matching run, also with `--ran-since`, `--ran-until` and `--result rejected` (a broker too old to select them itself gives the number of matching runs it sent, and `truncated` stays `true`). `--limit` is 100 by default and 500 at most; a larger value prints a warning. `history show` says in words how the job ended, who cancelled it and why (`outcome`), and the way of an order that changed brokers (`moved`); in `--json` these are `outcome` and `moved_from`. The text given with a cancel is part of these words, and `--result cancelled` and `--result failed` do not list the records of moved orders.
| `stats`, `runners`, `brokers` | statistics, runners (with the `ZONE` of each one relative to the asking hub; `explain` of a running job names the zone of its runner), brokers |
| `dashboard` | a page on 127.0.0.1, started in the background (the link is one line on stdout, closing the terminal does not stop it; a repeated call prints a fresh link; `--foreground` keeps it in the terminal until Ctrl+C; `down` stops it, and it ends with the hub); the queue grid has `Priority` (the effective priority, sortable), `Client label` (the `--as` label) and `Labels` (the profile labels) columns; Queue and History have filters (text, project, source, client label, runner, zone, broker, period; History also the result); History shows 20 runs a page (or 50, 100), newest first over all brokers, and its filters search every page, not only the one shown (each broker selects among all the runs it keeps and only by the fields you may see; from a broker too old for that the dashboard reads its newest 10 000 runs and selects itself, and one too old to count its runs shows its first page only); an order that moved between brokers is one row with its real outcome, shown as `moved` only while no broker that answered has its final record, and a mark at the right of the filters names the brokers that did not answer; a slow broker does not hold the page: a view waits 1 second at most, shows the last answer of that broker (as current while it is younger than 10 seconds, then grey), names the broker in the mark (`waiting: B`, the whole text in the tooltip or by a tap) and adds its rows and figures when the answer comes; `Reset filters` on every tab with filters clears them with the search and the period (Queue and History share one set); the job card says in words how the job ended, who cancelled it and why (`Outcome`) and which brokers the order passed (`Moved`); the queue says `shown N of M` when a broker's list limit cut orders; the tabs are Queue, History, Statistics and Nodes (`g q`, `g h`, `g s`, `g n`), and the Nodes graph is the one place for runners and machines (there are no Runners or Brokers tabs and no `g r`, `g b`); a click on a runner opens its card, built from the same rows as `runners <name>`; a job card has the tabs Details (the default), Runners and Log: Details has a "Needs from a runner" block (the requirements of the order and its arguments, for a reader who sees the order fields; a value under a sensitive name such as `token` or `password` is shown as `***`, as in the header of the log; `status <job>` prints the same block), Runners lists every runner as it is now with `fits` or `does not fit` and the reasons (unmanaged runners are left out: they take only their own slot; an older broker gives no verdicts and the tab says so; a saved page has no such tab), Log has the steps and the live log; a card opened by a link from another has a back arrow | The Nodes tab has a graph and a table (the switch is remembered by the browser): the table lists machines and runners with kind, zone, state, version, tags, free resources and queue (a runner name that several brokers have reads `broker:runner`), sorts by a column, and a row opens the same card as the graph. The filters by broker, zone and state act on both, and what they hide is counted (`hidden by filter: N`). The graph fits the window and stays still; the button `Expand` opens it on the full screen, where it zooms with the wheel, a pinch or the buttons `+`, `-` and `Fit` and moves by dragging, and `Collapse` or `Esc` returns it; the unmanaged runners of a machine are one line that opens. On a phone the rows are cards and the filters are behind the button `Filters`. A file to send is made by `status --html`. The queue numbers are one sequence over all brokers (priority first, then the time of the order), and a broker that does not answer keeps its last known runners with a note. The Queue tab shows the number of jobs (`N jobs`, `N of M jobs` under a filter).

What `stats` counts. A client that does not own the broker gets the figures of its own runs only, and the text, `--json` (`own_only`) and the Statistics tab say so. Unless `[visibility] others_orders` is `none`, one line `others: N runs, busy T` (`others` with `runs` and `busy_ms` in `--json`) adds up the runs of the other clients, slot holds included (a hold that still runs is counted once it ends, as in the owner's figures), with no project or profile; under `summary` it is left out when `stats` filters by `--project` or `--profile`, since those fields of other runs are hidden. An older broker sends neither.

Flags of `submit` and `run`: `--note`, `--platform`, `--timeout <s>` (lowers the profile timeout; sets it when the profile has none), `--mem 6144|512m|6g`, `--cpu <cores>` (replace the profile values for one run), `--arg name=value` (fills an argument the profile declares; repeatable), `--detach` (explicit; `submit` already detaches by default), `--no-detach` (`submit` only: the order is cancelled when the sending process exits, as `submit --wait` and `run` always do), `--quiet` (`submit` only: no hint block), `--no-intake-check` (`submit` and `run`: print the job id at once), `--dry-run` (`submit` and `run`: check the order and place nothing). A detached `submit` waits up to 5 s for the broker to take the order or refuse it: a refusal is then its answer (`job ... rejected (...)`, exit code 1, no job id) and the order is listed by `history` and `status --recent` with the reason; with no answer in time, or with `--no-intake-check`, it prints the job id and the refusal is found later by `wait` or `history show`. A detached `submit` prints only the job id to stdout and a hint block to stderr with ready-to-copy commands (`queued <job-id> (profile ..., label ...)`, `follow: localrunner wait <job-id>`, `log: localrunner log <job-id> --tail 50`, `result: localrunner wait <job-id> --json`, `cancel: localrunner cancel <job-id> --as <label>`); `--quiet`, `--json` and `run` print no block. `--dry-run` prints the profile with its arguments, the steps in full (the common ones, then `steps (zone lan):` and `steps (variant NAME):` blocks; only secret values are masked: values of arguments with a sensitive name, credentials in URLs, `Bearer` and `Basic` tokens, private keys and join codes, while an assignment such as `$env:NAME=...` stays readable), what the order claims (memory, CPU, disk, timeout, tags, programs, secrets, zones), every runner of the brokers the order may go to with `fits` (and `runs the steps of variant NAME` or `of zone NAME` when it does not get the common ones) or the reason it does not, and the verdict of intake (`--json` has `steps`, `zone_steps`, `variants` and `variant` per runner); no job id is taken and nothing is queued. The exit code is 0 when the order would be accepted (or would wait for a broker) and 1 when it would be refused; with `--json` the answer is one document with `accepted`. A broker that does not answer does not make it refused: when no broker that answered has a fit, the runners of those are listed, a silent broker reads `no answer`, and the verdict is that the order would wait (exit code 0), with the reason naming the silent broker and saying that `submit` refuses the order after its attempts if it stays silent. `--as` is required; inside GitHub Actions it defaults to `github:<workflow>/<job>`. Read commands accept `--json`.

Exit codes of waiting. `wait <job>`, `run` and `submit --wait` end with the exit code of the job; `wait <job> --json` ends with 0 when the job passed and 1 when it did not (a refused order included). Both add three codes of their own: 3, the connection to the hub was lost (the message names `localrunner wait <job>`; the order lives on, but one sent by `run` or `submit --wait` without `--detach` is cancelled when its sending process ends, except across an `upgrade`); 4, `--timeout` ran out (nothing is cancelled); 5, the wait itself failed (no hub, an unknown job). With several jobs the code is the first non-zero one, and with `--json` a 3, 4 or 5 wins over a 1. For a script or an agent use `localrunner wait <job> --json`: one line of JSON on standard output at the end, the progress on standard error; `broker`, `platform`, `runner_os` and `runner` of a finished order come from the record of the broker that ran it, also for a moved one. Do not compare the text of `status` in a loop: the ages in it change every second.

`wait` prints to standard error the reason the order waits and one line per change (`running on runner X`, `step NAME`, `finished: STATE`), and, when nothing was printed for 60 seconds and stdout or stderr is not a terminal, the line `still running, N s elapsed, state=<state>` (`waiting`, `running` or `finished`; for several orders the state is the aggregate: `running` if any runs, else `waiting`), so that an agent environment that cuts a silent command sees it is alive. The card of an order (`status <job>`, `history show`, the dashboard) shows its zones: the list given with `--zones`; without `--zones`, `zones: any (default)` when nothing restricts them, and `zones: local (from the profile)` (the zones it may run in) when the profile does. A waiting order that its broker gives back so that the hub places it at another broker prints `moved: ...` (`returned: ...` when the broker gave it back after an hour of offline runners) instead of `finished: cancelled`, so the first `finished:` line is always the result; with `--json` each line is a JSON object with `job` and `event`. For an order that had already finished when `wait` began, `wait` prints its stored log (the tail, or all of it with `--full`) before the result, as it does for a live order. When a job was stopped for exceeding the memory or the disk of its runner, `wait` prints `job <id>: stopped: memory above the runner ceiling (claim X MB, peak Y MB, ceiling Z MB); ceiling = mem_mb × 1.25; the peak is a lower bound: the job was stopped there; raise <key> in the profile`, and `history show` has the same `stopped` row and key. For a job that was held at the ceiling (the `limit` mode) and not stopped, the line reads `failed: memory at the runner ceiling (...); ...; the peak is a lower bound: the job was held at the ceiling; ...`, and the row of `history show` is `failed`. When the factor does not give the ceiling exactly it reads `ceiling ≈ mem_mb × 1.25 (rounded)`. `jobs`, `explain` and `history show` name the runner an order ran on and its operating system (the system the runner reported when the order was assigned is stored with the order, so a runner that later changes system does not change the record). A command that works longer than a second says so on stderr: `<what it does> (N s)`, with the name of the step (`starting the hub (6 s)`; `upgrade` names each one: the download, the plugin command it runs, the start of the hub) or the command and what it does (`status: asking the brokers (1 s)`: the progress of the command, not the state of a job). On a terminal it is one line, rewritten every second and erased at the end, and it is gone while a question or a password prompt is on the screen. Without a terminal (a pipe, ssh, an agent) a line is printed after one second and every five seconds after that, and each new step is named. stdout and `--json` are untouched; `wait` and `run` keep their own line per 60 seconds. A step that exits with code 127 gets the line `=== hint: exit 127: `PROGRAM` was not found on runner NAME; ... ===` in the output of `wait` and `run` and in `explain`: list the program in `programs` of the profile so the order goes to a runner that has it.

## Releasing

1. Put one version `X.Y.Z` everywhere: `version` of every `crates/*/Cargo.toml`, `image: al-localrunner:X.Y.Z` and `COPY --from=ghcr.io/alexpantiukhin/localrunner:X.Y.Z` in `install/compose.yaml`, `version` of `plugin/.claude-plugin/plugin.json` and `plugin/.codex-plugin/plugin.json`. Run `localrunner run rust-lock --as <label>` so `Cargo.lock` follows without a build (CI and the release build use `--locked`). A pre-release carries the suffix in all of them, for example `0.2.0-rc1`.
2. Open a pull request and wait for `ci-ok`: it is required for `main`, nothing is merged before it passes. A pull request that changes only these version lines (and the matching `version` entries of `Cargo.lock`), together with `.github/release-notes.md`, skips the `rust` matrix, because the same code was tested before the bump; the cheap `lockfile` job runs `cargo metadata --locked` instead, so a `Cargo.toml` and a `Cargo.lock` that disagree fail before the tag. Any other changed line or file, or a diff that cannot be read, runs the full matrix (`.github/scripts/version_only.py`).
3. Tag the merge commit `vX.Y.Z` and push the tag after the merge, on the merge commit: the first job of the `release` workflow fails at once when the tagged commit is not reachable from `main`. The workflow then builds the archives for five platforms and fails when `localrunner --version` differs from the tag, then (environment `release`, which may wait for approval) signs `SHA256SUMS` with the release key and publishes the archives with `install.sh` and `install.ps1`. `latest` does not point to a pre-release.
4. Check the release on one machine with `install.sh --upgrade --version X.Y.Z` (or `install.ps1`), then `localrunner doctor`. The broker OS service keeps its own copy of the binary and is updated by hand (see "Autostart, stop, update, uninstall"); other machines follow one by one, the broker first unless the major protocol version changes.
5. A plugin update reaches users only with a new plugin `version`: change the plugin files only together with a version bump.

## License

GPL-3.0-or-later: see [LICENSE](LICENSE). Additional terms (keep the author attribution in copies and documentation): [NOTICE](NOTICE).

