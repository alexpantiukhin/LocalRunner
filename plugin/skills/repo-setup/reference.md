# repo-setup reference

Fields the skill may propose. `localrunner profile check` has the last word.

## Profiles file `.localrunner/profiles.toml`

Only `[profile.<name>]`, `[needs.<name>]`, `[defaults]` and `[snippet]` are read at the top level; any other section is ignored and `profile check` warns about it (`[profiles.x]` is a typo).

`[profile.<name>]` keys:
- `command` (one step) or `steps` (an ordered list), never both.
- `timeout_s`, `mem_mb`, `cpu`: what the job holds while it runs. A profile may leave them out; then every run must bring `--timeout`, `--mem` and `--cpu` (the order is refused and names the missing flags), and `timeout_s` of a profile that has none is set by `--timeout`. A value counts as declared when the profile or every step declares it (the step timeouts add up).
- `disk_mb`: disk the job holds; no flag, optional.
- `full = "<profile>"`: in a narrow profile (one test or package) that declares no resources, the name of the profile of the full run that declares `timeout_s`, `mem_mb` and `cpu`; its values are the upper bound and the start of a first run with no history. `profile check` verifies it and warns about a profile that leaves values to the run without `full`.
- `platforms`: a list of platform names; `platform.<P>` tables override `command`, `steps`, `timeout_s`, `mem_mb`, `cpu`, `disk_mb` for one platform.
- `programs`: names, or `{ name = "...", check = "..." }`. List every program the command or a step runs (`python`, `git`, `node`): nothing reads the command text, so a profile without `programs` can land on a runner that does not have the program and fails there in milliseconds. A name may ask for a version: `name@0.6` (the number starts with these parts: `0.6.2`, not `0.60.0`) or `name>=0.6`; the newest suitable version of the runner is taken and its folder stands first in the `PATH` of the job (the same for `programs` of a variant; an entry of `when.programs` takes the same syntax but only selects the variant: it puts nothing on the `PATH`, so list the program in `programs` too). A runner matches only when its `runner.toml` states such a version, and the hub, the broker and the runner need a release with program versions (an older hub or broker refuses the order; an older runner states no versions).
- `tags`: resources held for the run; `exclusive`: tags nobody else may hold meanwhile.
- `exclusive_dir`: `true` or `false` (default). Orders sent from one directory (the worktree root) on one machine run one at a time in `local` and `shared`, where they share the live directory; they wait only for each other, and other directories and the runners of `lan` and `remote` are not affected. Propose it when two runs in one directory get in each other's way (a shared build directory, generated files) and the machine has more than one runner; put it in every profile that has the problem, or in the `[needs.<name>]` set they share. It needs 0.39.0 in the hub and in the broker (an older hub refuses the profile, an older broker does not hold the directory and the hub warns).
- `labels`: free-form names the broker policy can match (a rule with `label`); not requirements, so no runner has to declare them. Only the machine owner gives priority by a label, in `policy.toml`.
- `cache`: named caches kept on the runner between runs.
- `retry_on_disk`: `true` or `false` (default). An order that ran out of disk before its first step is placed on another runner by itself; `true` allows it after a step has run too, so propose it only when running the steps twice does no harm (tests, builds, never a deploy or a migration). It needs 0.34.0 on every machine that reads the profile.
- `services`: runner services the job needs.
- `secrets`: secret names, never values.
- `zones`: required in a profile with `command` or `steps` (the common block): the allowed runner zones as a list, `zones = ["local", "shared"]` (every zone: `["local", "shared", "lan", "remote"]`); write it in every profile you create, there is no default. The list is always intersected with the zones that have steps: the common block gives only `local` and `shared`, and `lan` and `remote` come only from their own `[profile.<name>.zone.<zone>]` block or from a variant matched by a filter, so listing all four without such steps still limits the profile to `local` and `shared`. `profile check` shows the zones a profile can really run in and warns `` `zones` lists lan, remote without steps for them `` (so `--strict` fails), and `submit` prints the same warning; remove the zones or add their steps (the `zone` shorthand gives no warning). `zone = "<farthest>"` (one of `local`, `shared`, `lan`, `remote`) also satisfies the rule and means every zone up to it; `zone` and `zones` together are an error. A profile with only `[profile.<name>.zone.<zone>]` blocks (no `command`, no `steps`) needs neither key, and a profile that inherits `zone` or `zones` from its `[needs.<name>]` set needs none either. A profile with a common block and neither key is refused, and only that profile, with the error `` a profile with `command` or `steps` must name its zones, for example zones = ["local", "shared"] (every zone: ["local", "shared", "lan", "remote"]) ``; the other profiles still run.
- `[profile.<name>.zone.<zone>]` with `command` or `steps`: the steps of that zone, replacing the common ones there and opening it (`shared` is a disk the broker owner lists in `[[shared]]`; `lan` and `remote` get code only from a variant of their own). Variants keep the step names of the common steps. `[profile.<name>.variant.<v>]` with `when = { zone = [...], platforms = [...], tags = [...], programs = [...], runner = [...] }` (up to 0.42.0 the key was `os`, which is now refused; upgrade hubs and clients before changing a profile) and `command` or `steps` picks steps by several properties of the runner at once (each key a list, any value; all keys must match; the first match in name order wins, no match keeps the zone or common steps): use it when one zone holds Windows and Linux runners that need different commands. A variant may have its own `programs`, which fully replace the ones of the profile for the runners it matches, nothing is merged: list every program that any of its steps needs, also one the profile already lists when the variant still uses it (`programs = ["python3"]` in the variant for macOS while the profile asks for `python`); a runner that lacks one of them does not fit and is not tried with the next variant, and without the key the list of the profile stays. Propose it instead of dropping a program from the profile when only some variants need it. It needs a release newer than 0.41.0 in the hub and in the broker (an older hub refuses the profile; the hub does not send such an order to an older broker and says which one to upgrade); the runner may be older. `profile check <profile>` prints the zone variants and the variants with their filters. An order picks zones with `--zones local,shared` (or `--max-zone shared`); the code to take (a branch, a tag or a commit) is an ordinary `--arg ref=...`; the order has no branch field. With a hub running, `profile check` also judges the profile against the runners of the hub (`--arg`, `--zones`/`--max-zone`, `--platform` shape the order it asks about; without `--platform` a profile that lists several platforms is judged for each, and a runner that takes it on one of them fits; `--json` has `runners`); it judges the fit of a runner only, not the acceptance rules of the broker.
- `needs`: the name of a `[needs.<name>]` set the profile inherits from, with field overrides.
- `[snippet]` (top level, `name = "text"`): `{@name}` in any `command` (profile, step, zone variant, variant, platform override, `prelude`) is replaced when the file is read; names are letters, digits, `_`, `-`. No conditions; an unknown name, or a `{@name}` inside a snippet (used or not), makes the whole file unusable; a `{placeholder}` of a snippet is an argument of the profiles that use it. Other text starting with `{@` stays as written. Needs a release newer than 0.41.0 in the hub and the command line (an older one runs `{@name}` literally).
- `args.<name>`: a named argument filled with `--arg name=value`; keys `one_of` or `pattern`, `default`, `many`, `join`. A command uses `{name}`; `{? text {name}}` is an optional segment. Spaces at the edges of a segment are dropped, so put the separator outside it: `--no-fail-fast {? -p {pkg}}`, not `--no-fail-fast{? -p {pkg}}` (that glues to `--no-fail-fast-p core`). `profile check <profile>` prints the command expanded with every optional argument given and with none given; read it after writing a template.

Example of a full profile and a narrow one for a part of it:

```toml
[profile.test-all]
zones     = ["local", "shared"]
command   = "cargo test --no-fail-fast"
timeout_s = 1800
mem_mb    = 8192
cpu       = 4

[profile.test]
zones   = ["local", "shared"]
command = "cargo test --no-fail-fast {? -p {pkg}} {? {filter}}"
full    = "test-all"

[profile.test.args.pkg]
pattern = "[a-z0-9_-]+"

[profile.test.args.filter]
pattern = "[A-Za-z0-9_:]+"
```

`localrunner run test-all --as <label>` runs everything with the declared values; `localrunner run test --arg pkg=core --arg filter=parse --timeout 300 --mem 2g --cpu 1 --as <label>` runs one package and one name filter with the values chosen for it. An argument without a `default` and outside `{? ...}` is required.

Step keys: `name`, `command`, `timeout_s`, `continue_on_failure`; also `mem_mb`, `cpu`, `tags`, `secrets`.

`[needs.<name>]` takes the shared requirement keys: `timeout_s`, `mem_mb`, `cpu`, `disk_mb`, `programs`, `tags`, `exclusive`, `exclusive_dir`, `cache`, `services`, `secrets`, `zone`, `zones`, `platforms`.

There is no `env`, no working directory, no `matrix` and no retry of a failed step or job (only `retry_on_disk`, above). Several commands in one environment are `steps` or one script called from `command`.

## Pitfalls

1. A profile with `platforms` or a `platform.*` table needs a runner that declares the platform: `localrunner config set runner:<name> platforms '["<platform>"]'` (the template has `platforms` commented out; a runner that declares none declares the one of its operating system, `windows`, `linux` or `macos`, and an explicit list replaces it, so list only platforms the runner does not get by itself, together with its own one). The zones of a profile are the ones it names in `zones`; a profile with no zone variants and `zones = ["local", "shared"]` runs only there. To run on a `lan` or `remote` runner add the zone to `zones` and give it a variant `[profile.X.zone.<zone>]`, whose steps bring the code (for example `git fetch` and `checkout` of `{ref}`, passed as `--arg ref=...`); a zone in `zones` that has no steps is always dropped (with or without variants), so a common block with all four zones still runs only in `local` and `shared`.
2. In `lan` and `remote` a job works in its own folder, which the runner deletes when the job ends: what must survive between runs (a dependency store, a build cache) is declared as a `cache` of the profile. In `local` and `shared` the job works in the client's directory.
3. A `keychain:` secret source is parsed but not read by `profile check`; prefer `file:` (made by `localrunner secret set`; it survives restarts and works for a runner that is an OS service; `profile check` only tells whether the file exists), `env:` only for a one-off run.
3. The secret names `PATH`, `HOME`, `TEMP`, `TMP` and `LOCALRUNNER_*` are reserved and fail the job.
4. The `check` of a profile's `programs` runs only on the runner, against its own `[programs]`.
5. Masking of secrets in output is job-wide and exact: never use short values such as `true` or `1` as secrets. Only declared secrets are masked in job output: every secret value goes into a `[secret.<name>]` and the profile asks for it; a value written in `[job_env]` or printed by the job any other way is shown as it is.

## Machine settings the skill may propose

Each is one command, run first with `--dry-run` (step 7 of the skill).

Runner keys, `localrunner config set runner:<name> <key> <value>` (the value is TOML; other text is a string). It changes only that runner: a runner that reads the template gets its own copy first. For every runner without an own copy use `localrunner config set runner-template <key> <value>`; an unknown runner name is refused:
- `platforms`, `tags`: a list such as `'["a", "b"]'`; it replaces the whole list, so read it first with `localrunner config get runner:<name> tags`.
- `programs.<name>`: `{}` or `'{ check = "..." }'`. The version is written by whoever registers the program: `programs.<name>.version` (a single entry) or a key `version` in the table. Several versions are a list, read and replaced only as a whole: `'[{ path = "/opt/x-0.5/bin/x", version = "0.5.0" }, { path = "/opt/x-0.6/bin/x", version = "0.6.0" }]'`; each entry needs an absolute `path` to a file named after the program and a distinct `version` of one to four numbers; the first entry is what a bare `name` gets. The `check` of each entry runs with its folder first in `PATH`.
- `secret.<name>.from`: `env:VAR`, or `file:/absolute/path` (a file with the value, one trailing line break dropped); a runner that becomes an OS service does not see your environment, so give it `file:`. An `env:` variable that only your shell has is lost when the runner is restarted from another shell (`upgrade` restarts a runner through its systemd user unit when `autostart on` made one, so an `EnvironmentFile` of the unit applies); the runner warns at start about a secret whose variable is unset or whose file is missing, and so do `doctor` and `upgrade` (before it restarts the runner). `localrunner secret set|list|remove <runner> ...` manages the `file:` form for you.
- `job_env.<NAME>`: a value; `job_env.inherit`: a list of exact names copied from the runner process at the start of each job (`'["ProgramFiles(x86)"]'`).
- `service.<name>.<key>` with the keys `start`, `ready_check`, `stop`, `ready_timeout_s`, `memory_mb`, `lifetime`, `idle_timeout_s`, `max_lifetime_s`, `reuse`.

Broker policy: `localrunner policy allow-secret <name> --label <label>` allows a secret for a client label (`[[secrets.allow]]`), `localrunner policy allow-service <name> --label <label>` a service (`[[services.allow]]`); `remove-secret` and `remove-service` take one back.

Which runner gets an order first, on the machine of the broker: `localrunner policy add-runner-rule <name> --when '{ profile = "test-all" }' --runners big-box,box-2` for the orders the condition matches (`remove-runner-rule <name>` takes it back, `localrunner policy check` lists the rules), `localrunner config set broker routing.runner_order '["box-1", "box-2"]'` for all the others.

Which broker gets an order is decided on the machine of the hub by stages (`[[brokers.stage]]`), managed with `localrunner policy`. A broker that can start the order now always goes first; then brokers equal on a stage go to the next one; `brokers.order` decides last. The stages:
- `localrunner policy add-broker-stage --by zone --order remote+lan,local`: the zones by preference, `+` puts two on one step (without a zone stage the zones have no priority);
- `localrunner policy add-broker-stage --by resources --prefer <smallest|largest> --measure <memory|cpu|fill|runners>`: what the order leaves free (`smallest` packs tightly), or the number of suitable runners;
- `localrunner policy add-broker-stage --by load --metric <jobs|busy|runs|fill> [--window 24h]`: the lowest load, jobs in work now or a figure over the window.

`--step <n>` (a period such as `10m` for `busy`) makes close values equal, `--at <n>` sets the place. Later: `localrunner policy change-broker-stage <n> ...`, `localrunner policy move-broker-stage <n> <m>`, `localrunner policy remove-broker-stage <n>`, or all the stages in one command with `localrunner policy set-broker-stages "[{ by = 'load', metric = 'jobs' }]"`. `localrunner config unset hub brokers.stage` returns to the default (one zone stage local, lan, remote). `--rule <name>` on each works on the stages of a rule (`--rule-number <n>` for a rule without a name). A list may use at most 8 different windows. While the file has no stages, `add-broker-stage` starts from the default zone stage, so the new stage comes after it (a new zone stage replaces it): `localrunner policy add-broker-stage --by load --metric jobs` spreads orders inside the nearest zone, and `set-broker-stages` with the load stage alone spreads them over all the zones.

For some orders only: `localrunner policy add-broker-rule <name> --when '{ mem_mb = { ge = 16384 } }' --order <broker>,<broker> --stages "[{ by = 'load', metric = 'jobs' }]"` (`--order`, `--stages` or both; the stages replace the whole list; `remove-broker-rule <name>` takes it back). The first matching rule wins. A file with the keys `strategy`, `broker_zone_order`, `balance_metric` or `balance_window` (0.34.0) is refused: `localrunner upgrade` shows the diff and offers to rewrite it; for a file that still has them, run the `localrunner policy set-broker-stages ...` command its error prints, with `--dry-run` first. The conditions are `project`, `profile`, `source`, `label`, `tag`, `platform`, `submitter_label`, `mem_mb`, `cpu`, `disk_mb`, `timeout_s`; a broker rule cannot use `client_label`. `localrunner explain <job> --verbose` shows which rule decided, the stages and the figures compared.

`localrunner config show runner:<name>` prints the path and the text of the file a runner reads (the one it was started with by `runner run --config`, its own copy or the template); `localrunner config unset runner:<name> <key>` returns a key to its default; `localrunner config show broker` the same for the broker policy.

Never propose `allow_elevated` or `allow_same_user_as_broker`.

## PowerShell (pwsh) in a step command

- End a step that runs a program with `exit ($LASTEXITCODE ?? 1)`, never `exit $LASTEXITCODE`: the latter exits 0 when the variable is unset and shows a failed step as green.
- `-Name=$var` is not expanded in pwsh arguments; write `('-Name=' + $var)`.
