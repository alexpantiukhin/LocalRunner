**New:**

- Runner core speed: `timeout_s` and `cpu` in hub values take a formula with `speed` (`profile set <profile> --timeout "200 + 400 / speed" --cpu "2 / speed"`). This machine is `1.0`; other machines are measured only on request (`runner speed --measure` or `Measure` in the dashboard, about ±10%), and you can set your own value instead. Step timeouts scale with the job timeout.
- `restart` drains runners, waits for their jobs and starts the same runners again, services included.
- `wait <job> --json` prints one line with the state, exit code, runner and reason, also for a moved order.
- The roles log who stopped them, and an unexpected end of a role is reported.
- macOS: the freeze helper of a user without a GUI session runs from a root-owned copy of the binary, so that user needs no access to your home directory.
- The dashboard Nodes table names the broker when two brokers have a runner of the same name.
- Fixes: a hub that started without a participant key connects to a broker joined later without a restart; `upgrade` starts again what ran before on macOS, works from a binary with any name and no longer advises to restart a service that runs another binary; a runner that runs a job is not shown as `offline` right after `upgrade`.

**Upgrade:** 0.43.0 and 0.44.0 nodes work together; a broker older than formulas gets the values of speed `1.0` with a warning. The broker database changes its format on the first start. Do not add formulas until every hub that reads the file is upgraded. Where the macOS helper runs as a LaunchDaemon, run `helper on` again after each upgrade. Update the plugin of your agent to 0.44.0.
