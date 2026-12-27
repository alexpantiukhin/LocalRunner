**New:** a profile can ask for a program version: `name@0.6` (any 0.6.x), `name>=0.6`, or just `name` (the first one the runner lists). A runner registers a version for a program, or several `path` + `version` entries, and the chosen one is put first in the job `PATH`. Set them in `runner.toml` or with `localrunner config set`; `runners`, the dashboard and refusal reasons show the versions.

**Changed:** a job asking for a program its runner no longer declares is refused at start; on Unix a file without the execute permission is not counted as a found program.

**Upgrade:** the protocol is unchanged, so 0.37.0 machines keep working next to 0.38.0 ones. Version requirements need the hub, the broker and the runner on 0.38.0; an older broker refuses such an order. The broker database moves to schema 14: a 0.37.0 broker does not open it, a rollback needs `broker.db.bak-13`. Update the plugin of your agent to 0.38.0.
