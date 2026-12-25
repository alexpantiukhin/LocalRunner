**Breaking:** the hub policy keys `strategy`, `broker_zone_order`, `balance_metric` and `balance_window` are gone, and a hub of 0.35.0 does not start with a file that has them. Brokers are now compared by an ordered list of stages (`zone`, `resources`, `load`), the only balancing mechanism. The error of the hub prints the ready `localrunner policy set-broker-stages` command for your file.

**New:** `runner add` and `runner delete`; `log --regex`; an own copy of the configuration for each edited runner and the explicit target `runner-template`; `Reset filters` on the dashboard.

**Changed:** `config`, `secret` and `doctor` use the file a runner was started with; `upgrade` rewrites outdated job hooks; orders that arrive together spread over the brokers, and a silent broker no longer delays the next orders; job output no longer delays heartbeats and state answers; a dashboard view waits one second at most for a slow broker; a moved order is one row with its real outcome; `explain` of a waiting order is shorter.

**Upgrade:** upgrade the hub first, rewrite its policy with the command from the error (`--dry-run` shows the change) and run `localrunner up hub`; upgrade the brokers too, as a 0.34.0 broker takes only part in the new stages.
