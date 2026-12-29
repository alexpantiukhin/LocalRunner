//! `policy allow-secret|remove-secret|allow-service|remove-service|add-local-user|
//! remove-local-user|add-shared|remove-shared|allow-remote-runner|remove-remote-runner|
//! add-runner-rule|remove-runner-rule` on the broker policy and `policy add-broker-rule|remove-broker-rule|add-broker-stage|change-broker-stage|
//! move-broker-stage|remove-broker-stage|set-broker-stages` on the hub policy: one record of a
//! list of tables, through the same change flow as `config set`.

use crate::commands::config_cmd::elevated_dirs;
use crate::config_edit::{
    add_local_user, add_name, add_rule, add_shared, edit_stages, plan, remove_local_user,
    remove_name, remove_rule, remove_shared, resolve, run_change_with, set_stages, stage_list,
    ApplyOpts, Change, ConfigDoc, Elevator, LiveRoles, OsElevator, RoleControl, RuleRef, StageEdit,
    Target,
};
use crate::paths::Layout;
use std::io::Write;
use toml_edit::{Array, Value};

/// A record of `policy.toml` or `hub-policy.toml` that a command adds or removes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Record {
    /// Allow secret `name` for `label` in `[[secrets.allow]]`.
    AllowSecret {
        /// The secret.
        name: String,
        /// The client label.
        label: String,
    },
    /// Take secret `name` from `label`.
    RemoveSecret {
        /// The secret.
        name: String,
        /// The client label.
        label: String,
    },
    /// Allow service `name` for `label` in `[[services.allow]]`.
    AllowService {
        /// The service.
        name: String,
        /// The client label.
        label: String,
    },
    /// Take service `name` from `label`.
    RemoveService {
        /// The service.
        name: String,
        /// The client label.
        label: String,
    },
    /// Add a `[[local_user]]` entry.
    AddLocalUser {
        /// The OS user.
        name: String,
        /// Its client label; none: the empty default.
        label: Option<String>,
    },
    /// Remove the `[[local_user]]` entry of an OS user.
    RemoveLocalUser {
        /// The OS user.
        name: String,
    },
    /// Add a `[[shared]]` block.
    AddShared {
        /// Its members.
        members: Vec<String>,
    },
    /// Remove the `[[shared]]` block with this set of members.
    RemoveShared {
        /// Its members.
        members: Vec<String>,
    },
    /// Allow a runner of another machine with a `[[remote_runner]]` entry.
    AllowRemoteRunner {
        /// The runner.
        name: String,
    },
    /// Remove the `[[remote_runner]]` entry of a runner.
    RemoveRemoteRunner {
        /// The runner.
        name: String,
    },
    /// Append a `[[brokers.rule]]` to the hub policy.
    AddBrokerRule {
        /// Name of the rule.
        name: String,
        /// Its `when` condition as a TOML inline table.
        when: String,
        /// `order`; empty: not set by the rule.
        order: Vec<String>,
        /// `stage`: a TOML list of inline tables; none: not set by the rule.
        stages: Option<String>,
    },
    /// Remove the `[[brokers.rule]]` of this name.
    RemoveBrokerRule {
        /// Name of the rule.
        name: String,
    },
    /// Change one stage of `[[brokers.stage]]` or of a rule.
    EditStage {
        /// The rule whose stages change, by name or by number.
        rule: Option<RuleRef>,
        /// The change.
        edit: StageEdit,
    },
    /// Replace whole lists of stages and take away the keys they replaced.
    SetStages {
        /// The list of `[brokers]`; none: left as it is.
        top: Option<String>,
        /// A rule and its list.
        rules: Vec<(RuleRef, String)>,
    },
    /// Append a `[[routing.rule]]` to the broker policy.
    AddRunnerRule {
        /// Name of the rule.
        name: String,
        /// Its `when` condition as a TOML inline table.
        when: String,
        /// `runner_order`.
        runners: Vec<String>,
    },
    /// Remove the `[[routing.rule]]` of this name.
    RemoveRunnerRule {
        /// Name of the rule.
        name: String,
    },
}

const SECRETS: &str = "secrets.allow";
const SERVICES: &str = "services.allow";
const BROKER_RULES: &str = "brokers.rule";
const BROKER_STAGES: &str = "brokers.stage";
const RUNNER_RULES: &str = "routing.rule";
const REMOTE_RUNNERS: &str = "remote_runner";

fn condition(text: &str) -> Result<Value, String> {
    text.trim()
        .parse::<Value>()
        .ok()
        .filter(Value::is_inline_table)
        .ok_or_else(|| {
            format!("--when expects an inline table such as {{ project = \"x\" }}, got `{text}`")
        })
}

fn names(items: &[String]) -> Value {
    Value::Array(items.iter().map(String::as_str).collect::<Array>())
}

fn of_rule(rule: &Option<RuleRef>) -> String {
    match rule {
        Some(RuleRef::Name(name)) => format!("of rule `{name}`"),
        Some(RuleRef::Number(n)) => format!("of rule number {n}"),
        None => "of [brokers]".into(),
    }
}

impl Record {
    /// The dotted key of the list the record belongs to.
    pub fn key(&self) -> &'static str {
        match self {
            Record::AllowSecret { .. } | Record::RemoveSecret { .. } => SECRETS,
            Record::AllowService { .. } | Record::RemoveService { .. } => SERVICES,
            Record::AddLocalUser { .. } | Record::RemoveLocalUser { .. } => "local_user",
            Record::AddShared { .. } | Record::RemoveShared { .. } => "shared",
            Record::AllowRemoteRunner { .. } | Record::RemoveRemoteRunner { .. } => REMOTE_RUNNERS,
            Record::AddBrokerRule { .. } | Record::RemoveBrokerRule { .. } => BROKER_RULES,
            Record::EditStage { rule: Some(_), .. } => BROKER_RULES,
            Record::EditStage { rule: None, .. } | Record::SetStages { .. } => BROKER_STAGES,
            Record::AddRunnerRule { .. } | Record::RemoveRunnerRule { .. } => RUNNER_RULES,
        }
    }

    /// The file the record belongs to.
    pub fn target(&self) -> Target {
        match self {
            Record::AddBrokerRule { .. }
            | Record::RemoveBrokerRule { .. }
            | Record::EditStage { .. }
            | Record::SetStages { .. } => Target::Hub,
            _ => Target::Broker,
        }
    }

    fn is_add(&self) -> bool {
        matches!(
            self,
            Record::AllowSecret { .. }
                | Record::AllowService { .. }
                | Record::AddLocalUser { .. }
                | Record::AddShared { .. }
                | Record::AllowRemoteRunner { .. }
                | Record::AddBrokerRule { .. }
                | Record::AddRunnerRule { .. }
        )
    }

    fn is_removal(&self) -> bool {
        !self.is_add() && !matches!(self, Record::EditStage { .. } | Record::SetStages { .. })
    }

    /// The command-line words of the record: the verb and its arguments.
    pub fn words(&self) -> Vec<String> {
        let named = |verb: &str, name: &str, label: &str| {
            vec![verb.into(), name.into(), "--label".into(), label.into()]
        };
        match self {
            Record::AllowSecret { name, label } => named("allow-secret", name, label),
            Record::RemoveSecret { name, label } => named("remove-secret", name, label),
            Record::AllowService { name, label } => named("allow-service", name, label),
            Record::RemoveService { name, label } => named("remove-service", name, label),
            Record::AddLocalUser { name, label } => {
                let mut out = vec!["add-local-user".to_string(), name.clone()];
                if let Some(label) = label {
                    out.extend(["--label".to_string(), label.clone()]);
                }
                out
            }
            Record::RemoveLocalUser { name } => vec!["remove-local-user".into(), name.clone()],
            Record::AddShared { members } => std::iter::once("add-shared".to_string())
                .chain(members.iter().cloned())
                .collect(),
            Record::RemoveShared { members } => std::iter::once("remove-shared".to_string())
                .chain(members.iter().cloned())
                .collect(),
            Record::AllowRemoteRunner { name } => vec!["allow-remote-runner".into(), name.clone()],
            Record::RemoveRemoteRunner { name } => {
                vec!["remove-remote-runner".into(), name.clone()]
            }
            Record::AddBrokerRule {
                name,
                when,
                order,
                stages,
            } => {
                let mut out: Vec<String> = ["add-broker-rule", name, "--when", when]
                    .map(String::from)
                    .to_vec();
                if !order.is_empty() {
                    out.extend(["--order".to_string(), order.join(",")]);
                }
                if let Some(stages) = stages {
                    out.extend(["--stages".to_string(), stages.clone()]);
                }
                out
            }
            Record::EditStage { rule, edit } => {
                let verb = |verb: &str, places: &[usize]| {
                    std::iter::once(verb.to_string())
                        .chain(places.iter().map(usize::to_string))
                        .collect::<Vec<String>>()
                };
                let mut out = match edit {
                    StageEdit::Add { fields, at } => {
                        let mut out = verb("add-broker-stage", &[]);
                        out.extend(fields.words());
                        if let Some(at) = at {
                            out.extend(["--at".to_string(), at.to_string()]);
                        }
                        out
                    }
                    StageEdit::Change { number, fields } => {
                        let mut out = verb("change-broker-stage", &[*number]);
                        out.extend(fields.words());
                        out
                    }
                    StageEdit::Move { from, to } => verb("move-broker-stage", &[*from, *to]),
                    StageEdit::Remove { number } => verb("remove-broker-stage", &[*number]),
                };
                if let Some(rule) = rule {
                    out.extend(rule.words());
                }
                out
            }
            Record::SetStages { top, rules } => {
                let mut out = vec!["set-broker-stages".to_string()];
                out.extend(top.clone());
                for (rule, list) in rules {
                    out.extend(rule.words());
                    out.push(list.clone());
                }
                out
            }
            Record::RemoveBrokerRule { name } => vec!["remove-broker-rule".into(), name.clone()],
            Record::AddRunnerRule {
                name,
                when,
                runners,
            } => [
                "add-runner-rule",
                name,
                "--when",
                when,
                "--runners",
                &runners.join(","),
            ]
            .map(String::from)
            .to_vec(),
            Record::RemoveRunnerRule { name } => vec!["remove-runner-rule".into(), name.clone()],
        }
    }

    fn describe(&self) -> String {
        match self {
            Record::AllowSecret { name, label } | Record::RemoveSecret { name, label } => {
                format!("secret `{name}` for label `{label}`")
            }
            Record::AllowService { name, label } | Record::RemoveService { name, label } => {
                format!("service `{name}` for label `{label}`")
            }
            Record::AddLocalUser { name, .. } | Record::RemoveLocalUser { name } => {
                format!("local user `{name}`")
            }
            Record::AddShared { members } | Record::RemoveShared { members } => {
                format!("shared block [{}]", members.join(", "))
            }
            Record::AllowRemoteRunner { name } | Record::RemoveRemoteRunner { name } => {
                format!("runner `{name}` of another machine")
            }
            Record::AddBrokerRule { name, .. } | Record::RemoveBrokerRule { name } => {
                format!("broker rule `{name}`")
            }
            Record::AddRunnerRule { name, .. } | Record::RemoveRunnerRule { name } => {
                format!("runner rule `{name}`")
            }
            Record::EditStage { rule, .. } => format!("the stages {}", of_rule(rule)),
            Record::SetStages { .. } => "the stages".into(),
        }
    }

    fn apply(&self, doc: &mut ConfigDoc) -> Result<usize, String> {
        let one = |done: bool| usize::from(done);
        match self {
            Record::AllowSecret { name, label } | Record::AllowService { name, label } => {
                add_name(doc, self.key(), label, name).map(one)
            }
            Record::RemoveSecret { name, label } | Record::RemoveService { name, label } => {
                remove_name(doc, self.key(), label, name)
            }
            Record::AddLocalUser { name, label } => {
                add_local_user(doc, name, label.as_deref()).map(one)
            }
            Record::RemoveLocalUser { name } => remove_local_user(doc, name).map(one),
            Record::AddShared { members } => add_shared(doc, members).map(one),
            Record::RemoveShared { members } => remove_shared(doc, members).map(one),
            Record::AllowRemoteRunner { name } => add_rule(doc, self.key(), name, &[]).map(one),
            Record::RemoveRemoteRunner { name } => remove_rule(doc, self.key(), name).map(one),
            Record::AddBrokerRule {
                name,
                when,
                order,
                stages,
            } => {
                let mut fields = vec![("when", condition(when)?)];
                if !order.is_empty() {
                    fields.push(("order", names(order)));
                }
                if let Some(text) = stages {
                    fields.push(("stage", stage_list(text)?));
                }
                add_rule(doc, self.key(), name, &fields).map(one)
            }
            Record::EditStage { rule, edit } => edit_stages(doc, rule.as_ref(), edit).map(|()| 1),
            Record::SetStages { top, rules } => set_stages(doc, top.as_deref(), rules).map(|()| 1),
            Record::AddRunnerRule {
                name,
                when,
                runners,
            } => {
                let fields = [("when", condition(when)?), ("runner_order", names(runners))];
                add_rule(doc, self.key(), name, &fields).map(one)
            }
            Record::RemoveBrokerRule { name } | Record::RemoveRunnerRule { name } => {
                remove_rule(doc, self.key(), name).map(one)
            }
        }
    }
}

/// One record command on a policy file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordArgs {
    /// The record.
    pub record: Record,
    /// Print the change and write nothing.
    pub dry_run: bool,
    /// Restart the role when the list applies only at its next start.
    pub restart: bool,
    /// In the elevated re-run: the SHA-256 of the file text the parent showed the diff for.
    pub expected_before: Option<String>,
}

/// The arguments of the elevated re-run of `args`: the directories of [`elevated_dirs`], then
/// the same command without `--dry-run`.
pub fn child_command(layout: &Layout, args: &RecordArgs, change: &Change) -> Vec<String> {
    let mut out = elevated_dirs(layout, change);
    out.push("policy".to_string());
    out.extend(args.record.words());
    if args.restart {
        out.push("--restart".to_string());
    }
    out
}

/// Reads the policy file of the record, applies the record and validates the result; nothing is written.
/// The count is how many records or names the command added or removed: 0 when an add found
/// the record already there. A remove of a record the file does not have is an error that names
/// the file.
pub fn plan_record(layout: &Layout, args: &RecordArgs) -> Result<(Change, usize), String> {
    let target = args.record.target();
    let path = resolve(layout, &target)?;
    let mut count = 0;
    let change = plan(layout, &target, |doc| {
        count = args.record.apply(doc)?;
        match count > 0 || args.record.is_add() {
            true => Ok(()),
            false => Err(format!(
                "{} is not in {}",
                args.record.describe(),
                path.display()
            )),
        }
    })?;
    Ok((change, count))
}

/// A record command on this machine, with the elevation of this OS.
pub async fn edit(layout: &Layout, args: RecordArgs, elevated_child: bool) -> Result<i32, String> {
    let (mut out, mut err) = (super::slow::stdout(), super::slow::stderr());
    edit_with(
        layout,
        args,
        elevated_child,
        &OsElevator,
        &LiveRoles,
        &mut out,
        &mut err,
    )
    .await
}

/// A record command with the given elevation, roles and output. An add of a record that is
/// already there says so and goes on like any command that changes nothing: the role is
/// still reloaded.
pub async fn edit_with(
    layout: &Layout,
    args: RecordArgs,
    elevated_child: bool,
    elevator: &dyn Elevator,
    roles: &dyn RoleControl,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<i32, String> {
    let (change, count) = plan_record(layout, &args)?;
    let what = args.record.describe();
    let removal = (args.record.is_removal() && !elevated_child).then(|| {
        let times = if count == 1 {
            "occurrence"
        } else {
            "occurrences"
        };
        format!("{count} {times}")
    });
    if args.record.is_add() && count == 0 && !elevated_child {
        let _ = writeln!(out, "{what} is already present");
    }
    let opts = ApplyOpts {
        dry_run: args.dry_run,
        restart: args.restart,
        elevated_child,
        args: child_command(layout, &args, &change),
        keys: vec![args.record.key().to_string()],
        expected_before: args.expected_before.clone(),
    };
    let result = run_change_with(
        layout,
        &args.record.target(),
        change,
        opts,
        elevator,
        roles,
        out,
        err,
    )
    .await;
    if let (Ok(0), Some(times)) = (&result, removal) {
        let _ = match args.dry_run {
            true => writeln!(out, "{what}: would remove {times}"),
            false => writeln!(out, "{what}: removed {times}"),
        };
    }
    result
}
