**New:**

- A profile variant may list its own `programs`, which replace the list of the profile.
- `[snippet]` of the profiles file: a text written once and used in commands as `{@name}`.
- The dashboard profile card has Details, Commands, Runners and History tabs, the table of profiles has filters by its columns, and a project can be removed from the list, also with `profile forget`.
- `upgrade` asks for administrator rights once, right after the confirmation, and waits for the jobs of runners that run as OS services before it restarts them.
- `stats` tells a client that sees only its own runs what the others used, where the visibility policy allows it.
- Fixes of `history` totals, `submit --dry-run` and `profile list` with a silent broker, `upgrade --dry-run` in an elevated shell, and of the output of `upgrade` staying open on Windows.

**Upgrade:** profiles with variant `programs` or `[snippet]` need the hub and the brokers on 0.42.0, so upgrade every machine before using them. A literal `{@name}` in a command without such a snippet is now an error. A Windows runner service started by 0.41.0 or older is not restarted by this upgrade: restart it as administrator once, when it runs no job. Update the plugin of your agent to 0.42.0.
