**New:**

- A broker serves only the runners of its own machine. A runner of another machine is refused unless the owner allows it: `localrunner policy allow-remote-runner`.
- Unmanaged GitHub Actions runners can be frozen while they have no free slot: a helper of the runner user suspends the idle listeners (`unmanaged helper on|off`). It is on by default, and `upgrade` installs its login entry for the registrations that exist.
- `status` and `explain` say why a waiting order was not moved to another runner.
- Services and autostart entries give jobs at least 4096 open files; on macOS the broker service restarts reliably and its binary belongs to root.
- The dashboard shows the zone on every row of the queue, the number of jobs and separate zone rings of the Nodes graph.
- The `repo-setup` skill writes profiles that fit as many runners as possible.

**Upgrade:** joined runners of other machines are refused right after the upgrade; allow them with `allow-remote-runner`, and the result of an order running on one at that moment is lost. A job that starts while `upgrade` restarts a runner service is stopped, so upgrade a machine when it is idle. The broker database moves to schema 15: an older broker does not open it, a rollback needs `broker.db.bak-14`. Update the plugin of your agent to 0.41.0.
