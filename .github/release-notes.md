**Fixes:**

- The speed measurement (`runner speed --measure`, `Measure` in the dashboard) no longer runs beside jobs. Each broker queues it as the job `speed-measurement`, ahead of the waiting orders: it starts when the running jobs and held slots end, and nothing else starts until it is done. The command returns at once, `localrunner cancel speed-measurement` drops it, and earlier values stay until new ones arrive. The `under load` mark is gone.

**Upgrade:** a 0.44.0 hub and a 0.44.1 broker, or the reverse, do not measure through each other, so upgrade every machine before you measure. Where the macOS helper runs as a LaunchDaemon, run `helper on` again after each upgrade. Update the plugin of your agent to 0.44.1.
