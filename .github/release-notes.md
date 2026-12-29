**New:** `exclusive_dir = true` in a profile runs the orders of one directory one at a time (off by default, within one broker). `profile check` shows the effective zones, warns about dropped ones and takes per-profile arguments.

**Fixed:** a second `slot acquire` no longer denies the waiting one, so a GitHub Actions job does not start without its slot. `upgrade` also updates the binaries that job hooks of other OS users call, asks for administrator rights once and ends with one summary. `doctor` prints commands that run as printed and reports node runners; `status` on a node without a hub names the broker it reads.

**Upgrade:** the protocol only gained optional fields, so 0.38.0 machines keep working next to 0.39.0 ones, and the databases do not change. The slot fix and `exclusive_dir` need the broker on 0.39.0; update the hooks' binaries on the node with it. Update the plugin of your agent to 0.39.0.
