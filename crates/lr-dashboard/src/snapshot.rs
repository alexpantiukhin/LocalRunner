use lr_core::{JobId, JobState};
use lr_proto::{DashboardJob, DashboardList, DashboardSnapshot, WireSource};
use serde_json::{json, Map, Value};
use std::fmt::Write;

const PAGE: &str = include_str!("page.html");
const LOGO: &str = include_str!("logo.svg");
const PROFILES_BUTTON: &str =
    "  <button type=\"button\" role=\"tab\" data-tab=\"profiles\">Profiles</button>\n";
const PROFILES_TAB: &str = r#"  <section id="tab-profiles" class="tab" hidden>
    <div class="bar"><label>Project <select id="pf-project"></select></label><button type="button" id="pf-forget" hidden>Remove project</button><span id="pf-root" class="caption"></span></div>
    <p id="pf-note" class="note" role="status" hidden></p>
    <div class="scroll"><table id="pf-table"><thead><tr id="pf-head"></tr></thead><tbody id="pf-body"></tbody></table></div>
    <p id="pf-empty" class="note" role="status" hidden></p>
    <dialog id="forget-dialog">
      <h2>Remove project</h2>
      <p id="forget-text"></p>
      <p id="forget-error" class="error" role="alert"></p>
      <div class="bar"><span class="grow"></span><button type="button" id="forget-no">Keep</button><button type="button" id="forget-yes" class="danger">Remove project</button></div>
    </dialog>
  </section>
"#;
const PROFILES_FILTERS: &str = r#"<section class="filters menu-item" id="pf-filters" aria-label="Filters of the profiles" hidden>
  <input id="pf-f-name" type="search" placeholder="profile ( / )" aria-label="Profile">
  <input id="pf-f-mem_mb" placeholder="mem_mb" aria-label="mem_mb" title="A number, a range (1024..4096, 1024.., ..4096) or - for no value">
  <input id="pf-f-cpu" placeholder="cpu" aria-label="cpu" title="A number, a range (2..4, 2.., ..4) or - for no value">
  <input id="pf-f-timeout_s" placeholder="timeout_s" aria-label="timeout_s" title="A number, a range (60..600, 60.., ..600) or - for no value">
  <input id="pf-f-disk_mb" placeholder="disk_mb" aria-label="disk_mb" title="A number, a range (1024..4096, 1024.., ..4096) or - for no value">
  <select id="pf-f-zones" aria-label="Zone"><option value="">any zone</option><option>local</option><option>shared</option><option>lan</option><option>remote</option></select>
  <input id="pf-f-tags" placeholder="tag" aria-label="Tag">
  <button type="button" id="pf-reset" disabled>Reset filters</button>
</section>
"#;
const PROFILE_CARD: &str = r#"<aside id="profile-card" class="card wide" hidden aria-label="Profile card">
  <div class="bar"><button type="button" id="profile-card-back" class="back" hidden></button></div>
  <div class="bar"><h2 id="profile-card-title"></h2><span class="grow"></span><button type="button" id="profile-card-close" aria-label="Close">×</button></div>
  <nav class="tabs" role="tablist" aria-label="Profile card">
    <button type="button" role="tab" id="profile-tab-details">Details</button>
    <button type="button" role="tab" id="profile-tab-commands">Commands</button>
    <button type="button" role="tab" id="profile-tab-runners">Runners</button>
    <button type="button" role="tab" id="profile-tab-history">History</button>
  </nav>
  <section id="profile-details"><dl id="profile-fields"></dl></section>
  <section id="profile-commands" hidden></section>
  <section id="profile-runners" hidden></section>
  <section id="profile-history" hidden>
    <div class="bar">
      <button type="button" id="pr-prev">Previous</button>
      <button type="button" id="pr-next">Next</button>
      <label>Runs per page <select id="pr-size"><option selected>20</option><option>50</option><option>100</option></select></label>
      <span id="pr-text" role="status"></span>
      <span id="pr-wait" class="await" role="status"></span>
    </div>
    <p id="pr-note" class="bar hint"></p>
    <p id="pr-empty" class="note" hidden></p>
    <div id="pr-table" class="scroll"><table><thead><tr id="pr-head"></tr></thead><tbody id="pr-body"></tbody></table></div>
  </section>
</aside>
"#;
/// The page stylesheet, served at `/app.css` and inlined into snapshots.
pub(crate) const STYLE: &str = include_str!("page.css");
/// The page code, served at `/app.js` and inlined into snapshots.
pub(crate) const SCRIPT: &str = concat!(
    include_str!("page_charts.js"),
    include_str!("page_load.js"),
    include_str!("page_graph.js"),
    include_str!("page.js")
);

fn icon_link() -> String {
    use base64::Engine;
    format!(
        "<link rel=\"icon\" href=\"data:image/svg+xml;base64,{}\">",
        base64::engine::general_purpose::STANDARD.encode(LOGO)
    )
}

fn csp_hash(text: &str) -> String {
    use base64::Engine;
    use sha2::Digest;
    let digest = sha2::Sha256::digest(text.as_bytes());
    format!(
        "'sha256-{}'",
        base64::engine::general_purpose::STANDARD.encode(digest)
    )
}

/// Line ends as the HTML parser leaves them, so the hash matches the text the browser hashes
/// whatever line ends the checkout has.
fn lf(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// The snapshot's policy: only the inlined page code and stylesheet run, by hash; nothing
/// is fetched.
fn snapshot_csp(style: &str, script: &str) -> String {
    format!(
        "default-src 'none'; style-src {}; script-src {}; img-src data:; connect-src 'none'; \
         base-uri 'none'; form-action 'none'",
        csp_hash(style),
        csp_hash(script)
    )
}

/// Escapes text for HTML element content and quoted attribute values.
pub fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

fn embed_json(value: &Value) -> String {
    let text = serde_json::to_string(value).unwrap_or_else(|_| "null".into());
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            _ => out.push(c),
        }
    }
    out
}

fn source_name(source: Option<WireSource>) -> &'static str {
    match source {
        Some(WireSource::Session) => "session",
        Some(WireSource::Github) => "github",
        None => "",
    }
}

fn state_name(state: JobState) -> String {
    serde_json::to_value(state)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

fn cell(out: &mut String, col: &str, text: &str) {
    let _ = write!(out, "<td data-col=\"{col}\">{}</td>", escape_html(text));
}

fn queue_row(out: &mut String, job: &DashboardJob) {
    let d = &job.detail;
    let s = &d.summary;
    let opt = |v: &Option<String>| v.clone().unwrap_or_default();
    let _ = write!(out, "<tr data-job=\"{}\">", escape_html(&s.job.0));
    cell(
        out,
        "position",
        &job.position.map(|p| p.to_string()).unwrap_or_default(),
    );
    cell(out, "job", &s.job.0);
    let rejected = s.state == JobState::Cancelled
        && matches!(s.reason, Some(lr_proto::ReasonCode::Rejected(_)));
    cell(
        out,
        "state",
        &if rejected {
            "rejected".to_string()
        } else {
            state_name(s.state)
        },
    );
    cell(
        out,
        "priority",
        &job.priority
            .or(s.priority)
            .map(|p| p.to_string())
            .unwrap_or_default(),
    );
    cell(out, "project", &opt(&s.project));
    cell(out, "source", source_name(d.source));
    cell(out, "client_label", &opt(&s.label));
    cell(out, "labels", &s.labels.join(", "));
    cell(out, "profile", &opt(&s.profile));
    cell(out, "cwd", &opt(&d.cwd));
    let broker = opt(&job.broker);
    let runner = match opt(&s.runner).strip_prefix("local:") {
        Some(rest) if !broker.is_empty() && broker != "local" => format!("{broker}:{rest}"),
        _ => opt(&s.runner),
    };
    cell(out, "runner", &runner);
    cell(out, "zone", s.zone.map(|z| z.as_str()).unwrap_or_default());
    cell(out, "broker", &broker);
    cell(out, "wait", &opt(&d.wait_reason));
    out.push_str("</tr>");
}

/// Table rows of the queue tab: running jobs first, then the queue and the outbox.
fn queue_rows(snapshot: &DashboardSnapshot) -> String {
    let mut out = String::new();
    for list in [
        DashboardList::Running,
        DashboardList::Queued,
        DashboardList::Outbox,
    ] {
        for job in snapshot.jobs.iter().filter(|j| j.list == list) {
            queue_row(&mut out, job);
        }
    }
    out
}

#[derive(Clone, Copy)]
pub(crate) enum Mode<'a> {
    Live { csrf: &'a str },
    Snapshot { logs: &'a [(JobId, String)] },
}

pub(crate) fn render(snapshot: &DashboardSnapshot, mode: Mode<'_>) -> String {
    let (style, script, csp, csrf, config) = match mode {
        Mode::Live { csrf } => (
            "<link rel=\"stylesheet\" href=\"/app.css\">".to_string(),
            "<script src=\"/app.js\" defer></script>".to_string(),
            String::new(),
            csrf.to_string(),
            json!({"live": true, "logs": {}}),
        ),
        Mode::Snapshot { logs } => {
            let logs: Map<String, Value> = logs
                .iter()
                .map(|(job, text)| (job.0.clone(), Value::String(text.clone())))
                .collect();
            let (style, script) = (lf(STYLE), lf(SCRIPT));
            (
                format!("<style>{style}</style>"),
                format!("<script>{script}</script>"),
                format!(
                    "<meta http-equiv=\"Content-Security-Policy\" content=\"{}\">",
                    snapshot_csp(&style, &script)
                ),
                String::new(),
                json!({"live": false, "with_logs": !logs.is_empty(), "logs": logs}),
            )
        }
    };
    let without_logs = matches!(mode, Mode::Snapshot { logs } if logs.is_empty());
    let data = if without_logs {
        let mut bare = snapshot.clone();
        for job in &mut bare.jobs {
            job.last_lines.clear();
        }
        serde_json::to_value(&bare)
    } else {
        serde_json::to_value(snapshot)
    }
    .unwrap_or(Value::Null);
    let live_only = |part: &str| match mode {
        Mode::Live { .. } => part.to_string(),
        Mode::Snapshot { .. } => String::new(),
    };
    fill(
        PAGE,
        &[
            ("PROFILES_BUTTON", live_only(PROFILES_BUTTON)),
            ("PROFILES_TAB", live_only(PROFILES_TAB)),
            ("PROFILES_FILTERS", live_only(PROFILES_FILTERS)),
            ("PROFILE_CARD", live_only(PROFILE_CARD)),
            ("CSP", csp),
            ("CSRF", escape_html(&csrf)),
            ("ICON", icon_link()),
            ("LOGO", LOGO.to_string()),
            ("STYLE", style),
            ("TAKEN", escape_html(&snapshot.taken_at.to_string())),
            ("QUEUE_ROWS", queue_rows(snapshot)),
            ("CONFIG", embed_json(&config)),
            ("DATA", embed_json(&data)),
            ("SCRIPT", script),
        ],
    )
}

/// Substitutes `{{KEY}}` placeholders of the template in one pass, so substituted text is
/// never scanned for placeholders again.
fn fill(template: &str, values: &[(&str, String)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let found = after.find("}}").and_then(|end| {
            let key = &after[..end];
            values
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| (v, end))
        });
        match found {
            Some((value, end)) => {
                out.push_str(value);
                rest = &after[end + 2..];
            }
            None => {
                out.push_str("{{");
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// The dashboard as one self-contained HTML file (`status --html`): styles,
/// code and data are inline, nothing is fetched, live updates and actions are off. Logs are
/// embedded only when `logs` is not empty, since they may hold secrets from profile commands.
pub fn render_snapshot(snapshot: &DashboardSnapshot, logs: &[(JobId, String)]) -> String {
    render(snapshot, Mode::Snapshot { logs })
}
