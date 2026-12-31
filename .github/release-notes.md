**New:**

- The profile key of `when` is `platforms` (was `os`). A runner that lists no `platforms` declares the one of its operating system.
- `down` drains a runner installed as a Windows service, and `--wait` waits for it to stop.
- macOS: a runner user without a GUI session runs the freeze helper as a system LaunchDaemon (`sudo <bin> unmanaged helper on --user <name>`).
- `submit --dry-run` prints the steps in full per zone and variant; `profile check` judges runners without argument values and asks the broker about secrets.
- `status` shows one short "not moved" entry per broker, `explain` groups equal reasons, dashboard size filters take units, Stats rows mark brokers that show your own runs only.
- `profile` commands accept the folder name of a project without `origin`; an empty `history` says so.
- Fixes: `upgrade` no longer loops on a runner service that systemd starts again, names an outdated broker service and the runners no freeze helper covers, and finds the installation without `--dir`; `uninstall` takes back the job hooks of unmanaged runners; installers run `doctor` from the installed binary; a closed output pipe no longer panics.

**Upgrade:** upgrade every machine first (brokers, then hubs, clients and runners; 0.42.0 and 0.43.0 nodes work together), and only then change profiles from `os` to `platforms`: 0.42.0 refuses `platforms` and 0.43.0 refuses `os`. Where the macOS helper runs as a LaunchDaemon, run `helper on` again after each upgrade. Update the plugin of your agent to 0.43.0.
