use super::document::ConfigDoc;
use lr_hub::stage::stages_toml;
use lr_hub::{removed_key_stages, Stage, REMOVED_BROKER_KEYS};
use toml_edit::{Array, ArrayOfTables, InlineTable, Item, RawString, Table, TableLike, Value};

const STAGE: &str = "stage";

/// Which `[[brokers.rule]]` a command changes. A name and a number are told apart by the flag, as
/// a rule may be named like a number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuleRef {
    /// The rule of this name.
    Name(String),
    /// The rule at this place in the file, from 1, with or without a name.
    Number(usize),
}

impl RuleRef {
    /// The flag that names the rule and its value.
    pub fn words(&self) -> [String; 2] {
        match self {
            RuleRef::Name(name) => ["--rule".into(), name.clone()],
            RuleRef::Number(n) => ["--rule-number".into(), n.to_string()],
        }
    }
}

/// The keys of one `[[brokers.stage]]`; an absent one is not written.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StageFields {
    /// `by`: `zone`, `resources` or `load`.
    pub by: Option<String>,
    /// `order` of a zone stage; empty: not given.
    pub order: Vec<String>,
    /// `prefer` of a resources stage.
    pub prefer: Option<String>,
    /// `measure` of a resources stage.
    pub measure: Option<String>,
    /// `metric` of a load stage.
    pub metric: Option<String>,
    /// `window` of a load stage.
    pub window: Option<String>,
    /// `step`: a whole number, or a period for `metric = "busy"`.
    pub step: Option<String>,
}

impl StageFields {
    fn values(&self) -> Vec<(&'static str, Value)> {
        let text = |v: &Option<String>| v.as_deref().map(Value::from);
        let order: Array = self.order.iter().map(String::as_str).collect();
        let step = self.step.as_deref().map(|s| match s.parse::<i64>() {
            Ok(n) => Value::from(n),
            Err(_) => Value::from(s),
        });
        [
            ("by", text(&self.by)),
            ("order", (!order.is_empty()).then_some(Value::Array(order))),
            ("prefer", text(&self.prefer)),
            ("measure", text(&self.measure)),
            ("metric", text(&self.metric)),
            ("window", text(&self.window)),
            ("step", step),
        ]
        .into_iter()
        .filter_map(|(key, v)| Some((key, v?)))
        .collect()
    }

    /// The flags that give these keys.
    pub fn words(&self) -> Vec<String> {
        let order = (!self.order.is_empty()).then(|| self.order.join(","));
        [
            ("--by", &self.by),
            ("--order", &order),
            ("--prefer", &self.prefer),
            ("--measure", &self.measure),
            ("--metric", &self.metric),
            ("--window", &self.window),
            ("--step", &self.step),
        ]
        .into_iter()
        .filter_map(|(flag, v)| Some([flag.to_string(), v.clone()?]))
        .flatten()
        .collect()
    }
}

/// One change of a list of stages; places are counted from 1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StageEdit {
    /// Add a stage at a place; none: last.
    Add {
        /// Its keys.
        fields: StageFields,
        /// Its place in the new list.
        at: Option<usize>,
    },
    /// Set the given keys of a stage; with `by` the whole stage is replaced.
    Change {
        /// Its place.
        number: usize,
        /// The new values.
        fields: StageFields,
    },
    /// Move a stage to another place.
    Move {
        /// Its place.
        from: usize,
        /// Its new place.
        to: usize,
    },
    /// Remove a stage; the last one leaves an explicit empty list.
    Remove {
        /// Its place.
        number: usize,
    },
}

#[derive(Clone)]
enum Entry {
    Table(Table),
    Inline(InlineTable),
}

impl Entry {
    fn fields(&self) -> &dyn TableLike {
        match self {
            Entry::Table(t) => t,
            Entry::Inline(t) => t,
        }
    }

    fn fields_mut(&mut self) -> &mut dyn TableLike {
        match self {
            Entry::Table(t) => t,
            Entry::Inline(t) => t,
        }
    }

    fn is_zone(&self) -> bool {
        self.fields().get("by").and_then(Item::as_str) == Some("zone")
    }

    fn set(&mut self, values: Vec<(&'static str, Value)>) {
        let fields = self.fields_mut();
        for (key, mut value) in values {
            match fields.get_mut(key).and_then(Item::as_value_mut) {
                Some(old) => {
                    *value.decor_mut() = old.decor().clone();
                    *old = value;
                }
                None => {
                    fields.insert(key, Item::Value(value));
                }
            }
        }
        if let Entry::Inline(table) = self {
            table.fmt();
        }
    }
}

fn broken() -> String {
    format!("`{STAGE}` is not a list of tables")
}

fn inline_entries(array: &Array) -> Result<Vec<Entry>, String> {
    array
        .iter()
        .map(|v| {
            let table = v.as_inline_table().cloned();
            table.map(Entry::Inline).ok_or_else(broken)
        })
        .collect()
}

fn read(level: &dyn TableLike) -> Result<Option<Vec<Entry>>, String> {
    match level.get(STAGE) {
        None => Ok(None),
        Some(Item::ArrayOfTables(tables)) => {
            Ok(Some(tables.iter().cloned().map(Entry::Table).collect()))
        }
        Some(Item::Value(Value::Array(array))) => inline_entries(array).map(Some),
        Some(_) => Err(broken()),
    }
}

fn retyped(value: &Value) -> Value {
    match value {
        Value::String(text) => Value::from(text.value().as_str()),
        Value::Array(items) => Value::Array(items.iter().map(retyped).collect()),
        other => {
            let mut other = other.clone();
            other.decor_mut().clear();
            other
        }
    }
}

fn inline(entry: &Entry) -> InlineTable {
    let mut out = InlineTable::new();
    for (key, item) in entry.fields().iter() {
        if let Some(value) = item.as_value() {
            out.insert(key, retyped(value));
        }
    }
    out.fmt();
    out
}

fn default_entries() -> Vec<Entry> {
    Stage::defaults()
        .iter()
        .filter_map(|s| s.to_toml().parse::<Value>().ok())
        .filter_map(|v| v.as_inline_table().cloned())
        .map(Entry::Inline)
        .collect()
}

fn has_comment(value: &Value) -> bool {
    let decor = value.decor();
    [decor.prefix(), decor.suffix()]
        .into_iter()
        .flatten()
        .any(|raw| raw.as_str().is_some_and(|t| t.contains('#')))
}

fn array_of(entries: Vec<Entry>, old: Option<&Array>, lines: bool) -> Array {
    let mut array = Array::new();
    for entry in entries {
        let mut value = match entry {
            Entry::Inline(table) => Value::InlineTable(table),
            Entry::Table(_) => Value::InlineTable(inline(&entry)),
        };
        if !has_comment(&value) {
            let prefix = match (lines, array.is_empty()) {
                (true, _) => "\n  ",
                (false, true) => "",
                (false, false) => " ",
            };
            *value.decor_mut() = toml_edit::Decor::new(prefix, "");
        }
        array.push_formatted(value);
    }
    if let Some(old) = old {
        array.set_trailing(old.trailing().clone());
        array.set_trailing_comma(old.trailing_comma() && !array.is_empty());
    } else if lines && !array.is_empty() {
        array.set_trailing("\n");
        array.set_trailing_comma(true);
    }
    array
}

fn tables_of(entries: Vec<Entry>, old: &ArrayOfTables) -> ArrayOfTables {
    let places: Vec<Option<usize>> = old.iter().map(Table::position).collect();
    let mut tables = ArrayOfTables::new();
    for (i, entry) in entries.into_iter().enumerate() {
        let mut table = match entry {
            Entry::Table(table) => table,
            Entry::Inline(_) => {
                let mut table = Table::new();
                for (key, value) in inline(&entry).iter() {
                    table.insert(key, Item::Value(value.clone()));
                }
                table
            }
        };
        if let Some(place) = places.get(i).or(places.last()).copied().flatten() {
            table.set_position(place);
        }
        tables.push(table);
    }
    tables
}

fn store(level: &mut dyn TableLike, entries: Vec<Entry>, lines: bool) {
    let item = match level.get(STAGE) {
        Some(Item::ArrayOfTables(old)) if !entries.is_empty() => {
            Item::ArrayOfTables(tables_of(entries, old))
        }
        Some(Item::Value(Value::Array(old))) => {
            let mut array = array_of(entries, Some(old), several_lines(old));
            *array.decor_mut() = old.decor().clone();
            Item::Value(Value::Array(array))
        }
        _ => Item::Value(Value::Array(array_of(entries, None, lines))),
    };
    level.insert(STAGE, item);
}

fn several_lines(array: &Array) -> bool {
    let breaks = |raw: Option<&toml_edit::RawString>| {
        raw.and_then(|r| r.as_str())
            .is_some_and(|t| t.contains('\n'))
    };
    breaks(Some(array.trailing())) || array.iter().any(|v| breaks(v.decor().prefix()))
}

fn rule_place(brokers: &dyn TableLike, rule: &RuleRef) -> Result<usize, String> {
    let names: Vec<Option<&str>> = match brokers.get("rule") {
        Some(Item::ArrayOfTables(rules)) => rules
            .iter()
            .map(|r| r.get("name").and_then(Item::as_str))
            .collect(),
        Some(Item::Value(Value::Array(rules))) => rules
            .iter()
            .map(|r| r.as_inline_table()?.get("name").and_then(Value::as_str))
            .collect(),
        _ => Vec::new(),
    };
    match rule {
        RuleRef::Name(name) => names
            .iter()
            .position(|n| *n == Some(name.as_str()))
            .ok_or_else(|| {
                format!("no [[brokers.rule]] is named `{name}` (a rule without a name is given with --rule-number)")
            }),
        RuleRef::Number(n) if (1..=names.len()).contains(n) => Ok(n - 1),
        RuleRef::Number(n) => Err(format!(
            "there is no [[brokers.rule]] number {n}: the file has {} (counted from 1)",
            names.len()
        )),
    }
}

fn level<'a>(
    doc: &'a mut ConfigDoc,
    rule: Option<&RuleRef>,
) -> Result<(&'a mut dyn TableLike, bool), String> {
    let root = doc.inner_mut().as_table_mut();
    let brokers = root
        .entry("brokers")
        .or_insert_with(|| Item::Table(Table::new()));
    let lines = !brokers.is_inline_table();
    let brokers = brokers
        .as_table_like_mut()
        .ok_or("`brokers` is not a table")?;
    let Some(rule) = rule else {
        return Ok((brokers, lines));
    };
    let place = rule_place(brokers, rule)?;
    match brokers.get_mut("rule") {
        Some(Item::ArrayOfTables(rules)) => rules
            .get_mut(place)
            .map(|t| (t as &mut dyn TableLike, true)),
        Some(Item::Value(Value::Array(rules))) => rules
            .get_mut(place)
            .and_then(Value::as_inline_table_mut)
            .map(|t| (t as &mut dyn TableLike, false)),
        _ => None,
    }
    .ok_or_else(|| "`brokers.rule` is not a list of tables".to_string())
}

fn place(number: usize, len: usize) -> Result<usize, String> {
    match number {
        n if (1..=len).contains(&n) => Ok(n - 1),
        n => Err(format!(
            "there is no stage {n}: the list has {len} (counted from 1)"
        )),
    }
}

/// Applies `edit` to `[[brokers.stage]]`, or to the stages of the `[[brokers.rule]]` that `rule`
/// names. A list the file does not have starts as the one in effect:
/// the stages of `[brokers]` for a rule, else the default zone stage, which a zone stage added to
/// it replaces.
pub fn edit_stages(
    doc: &mut ConfigDoc,
    rule: Option<&RuleRef>,
    edit: &StageEdit,
) -> Result<(), String> {
    let above = read(level(doc, None)?.0)?;
    let (level, lines) = level(doc, rule)?;
    let own = read(level)?;
    let inherited = own.is_none();
    let mut entries = own.unwrap_or_else(|| match above {
        Some(above) => above.iter().map(|e| Entry::Inline(inline(e))).collect(),
        None => default_entries(),
    });
    match edit {
        StageEdit::Add { fields, at } => {
            let mut entry = Entry::Inline(InlineTable::new());
            entry.set(fields.values());
            if inherited && entry.is_zone() {
                entries.retain(|e| !e.is_zone());
            }
            let index = match at {
                None => entries.len(),
                Some(n) => place(*n, entries.len() + 1)
                    .map_err(|_| format!("--at {n} is outside 1..={}", entries.len() + 1))?,
            };
            entries.insert(index, entry);
        }
        StageEdit::Change { number, fields } => {
            let index = place(*number, entries.len())?;
            let entry = &mut entries[index];
            if fields.by.is_some() {
                entry.fields_mut().clear();
            }
            entry.set(fields.values());
        }
        StageEdit::Move { from, to } => {
            let from = place(*from, entries.len())?;
            let to = place(*to, entries.len())?;
            let entry = entries.remove(from);
            entries.insert(to, entry);
        }
        StageEdit::Remove { number } => {
            let index = place(*number, entries.len())?;
            entries.remove(index);
        }
    }
    store(level, entries, lines);
    Ok(())
}

/// Reads a list of stages typed as a TOML array of inline tables.
pub fn stage_list(text: &str) -> Result<Value, String> {
    let wrong = || {
        format!(
            "the stages are a list such as [{{ by = 'load', metric = 'jobs' }}] (empty: []), got `{text}`"
        )
    };
    let value = text.trim().parse::<Value>().map_err(|_| wrong())?;
    let array = value.as_array().ok_or_else(wrong)?;
    let entries = inline_entries(array).map_err(|_| wrong())?;
    let entries = entries.iter().map(|e| Entry::Inline(inline(e))).collect();
    Ok(Value::Array(array_of(entries, None, false)))
}

fn comments_in(raw: Option<&RawString>, out: &mut Vec<String>) {
    let lines = raw.and_then(RawString::as_str).into_iter();
    let comments = lines.flat_map(str::lines).map(str::trim);
    out.extend(comments.filter(|l| l.starts_with('#')).map(String::from));
}

fn comments_of(value: &Value, out: &mut Vec<String>) {
    comments_in(value.decor().prefix(), out);
    if let Value::Array(items) = value {
        items.iter().for_each(|item| comments_of(item, out));
        comments_in(Some(items.trailing()), out);
    }
    comments_in(value.decor().suffix(), out);
}

fn take_key(level: &mut dyn TableLike, key: &str) -> Vec<String> {
    let mut comments = Vec::new();
    if let Some(key) = level.key(key) {
        comments_in(key.leaf_decor().prefix(), &mut comments);
    }
    if let Some(value) = level.remove(key).as_ref().and_then(Item::as_value) {
        comments_of(value, &mut comments);
    }
    comments
}

/// Puts the stages that do the same in place of the keys they replaced, wherever the file has
/// them; a file without such keys stays as it is.
pub fn replace_removed_keys(doc: &mut ConfigDoc) -> Result<(), String> {
    let found = removed_key_stages(&doc.render()).map_err(|e| e.to_string())?;
    let Some(found) = found else {
        return Ok(());
    };
    let top = found.brokers.as_deref().map(stages_toml);
    let rules: Vec<(RuleRef, String)> = found
        .rules
        .iter()
        .map(|(number, stages)| (RuleRef::Number(*number), stages_toml(stages)))
        .collect();
    set_stages(doc, top.as_deref(), &rules)
}

/// Replaces the whole list of `[brokers]` (when `top` is given) and of each given rule, and takes
/// away the keys the stages replaced at the same places; their comments stay above the list.
pub fn set_stages(
    doc: &mut ConfigDoc,
    top: Option<&str>,
    rules: &[(RuleRef, String)],
) -> Result<(), String> {
    let lists = top
        .map(|list| (None, list))
        .into_iter()
        .chain(rules.iter().map(|(n, l)| (Some(n), l.as_str())));
    for (rule, list) in lists {
        let list = stage_list(list)?;
        let entries = inline_entries(list.as_array().ok_or_else(broken)?)?;
        let (level, lines) = level(doc, rule)?;
        let mut comments = Vec::new();
        for key in REMOVED_BROKER_KEYS {
            comments.extend(take_key(level, key));
        }
        level.remove(STAGE);
        store(level, entries, lines);
        if let Some(mut key) = level.key_mut(STAGE).filter(|_| lines) {
            if !comments.is_empty() {
                let above: String = comments.iter().map(|c| format!("{c}\n")).collect();
                key.leaf_decor_mut().set_prefix(above);
            }
        }
    }
    Ok(())
}
