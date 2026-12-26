**Breaking:** job output masks only the values of declared secrets. Nothing is guessed from field names or value shapes any more, so a secret that a job prints without declaring it is visible, and `[redact] fields` no longer applies to job output. Declare everything secret as a secret; values of `[job_env]` are not masked.

**New:** `explain` and `history show` say why a runner restarted under a job (a stop request, a reboot or unknown); step output written in the Windows OEM code page is readable; `doctor` run with `sudo` or elevated checks the installation of its owner, job hooks included.

**Changed:** `profile check` prints one line per profile (the full report: a profile name or `--verbose`); the `upgrade` plan is short lines that follow its flags; a silent `plugin list` of an agent is given up after 15 s with the manual commands; the dashboard reads history much faster, marks a slow broker in a place of its own and greys old rows; `doctor` no longer warns about queue waiting lines; the proot warning is one line.

**Upgrade:** the protocol is unchanged, so 0.36.0 machines keep working next to 0.37.0 ones. Update the plugin of your agent to 0.37.0.
