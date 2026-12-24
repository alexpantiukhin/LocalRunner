**New:** preference rules for brokers and runners in the hub and broker policy and the `balanced` broker strategy; `[cache] min_free_gb` and a retry on another runner for an order that failed on disk (`retry_on_disk`); the log starts with the job id, the profile and the arguments; `status --json` and `wait --json` carry `finished`; a new node graph, history search and a phone layout on the dashboard.

**Changed:** `wait` has distinct exit codes for a job that did not pass and a wait that failed. Arguments with a sensitive name (`token`, `password`, ...) are shown as `***` everywhere, as the log already did. `upgrade` has one confirmation interface and updates the broker service in the same stop.

**Upgrade:** upgrade the hub and every broker before using the new keys: `balanced`, the preference rules and `retry_on_disk` need 0.34.0 on every machine that reads them.
