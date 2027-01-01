//! Reads of runs: one record with all its rows, the filtered history, statistics.

use crate::codec::{
    col_enum, col_json, col_opt_time, col_opt_u64, col_time, col_u64, final_list, time, Text,
};
use crate::db::R;
use lr_abstractions::store::compute_stats;
use lr_abstractions::{
    Ending, GithubRunRow, JobFilter, JobKey, JobLogRow, JobPage, JobRecord, JobRow, JobSpecRow,
    OrderRow, Stats, StatsQuery, StepRow, MOVED_CODE, REJECTED_PREFIX, SLOT_MARK,
};
use lr_core::{CpuHeld, JobId, JobState, RanWith, Timestamp};
use rusqlite::types::Value;
use rusqlite::{params_from_iter, Connection, OptionalExtension, Row};

const JOB_COLUMNS: &str = "client_key, id, project, source, label, note, cwd, profile, \
    platform, runner_name, client_machine, client_label, os_user, secrets, \
    queued_at, started_at, finished_at, state, exit_code, cancelled_by, \
    cancel_reason, peak_mem_mb, peak_disk_mb, zone, priority, rule, runner_os, \
    cpu_held_ms, cpu_run_ms, cpu_quota, ran_timeout_s, ran_cpu, ran_speed_milli";

fn ran_with(r: &Row<'_>) -> rusqlite::Result<Option<RanWith>> {
    let timeout_s = col_opt_u64(r, 30)?;
    let (cpu, speed_milli): (Option<u32>, Option<u32>) = (r.get(31)?, r.get(32)?);
    Ok(match (timeout_s, cpu, speed_milli) {
        (Some(timeout_s), Some(cpu), Some(speed_milli)) => Some(RanWith {
            timeout_s,
            cpu,
            speed_milli,
        }),
        _ => None,
    })
}

fn cpu_held(r: &Row<'_>) -> rusqlite::Result<Option<CpuHeld>> {
    let (held, run) = (col_opt_u64(r, 27)?, col_opt_u64(r, 28)?);
    let cores: Option<f64> = r.get(29)?;
    Ok(match (held, run, cores) {
        (Some(held_ms), Some(run_ms), Some(cores)) => Some(CpuHeld {
            held_ms,
            run_ms,
            cores: cores as f32,
        }),
        _ => None,
    })
}

fn job_row(r: &Row<'_>) -> rusqlite::Result<JobRow> {
    Ok(JobRow {
        key: JobKey {
            client: r.get(0)?,
            job: JobId(r.get(1)?),
        },
        project: r.get(2)?,
        source: col_enum(r, 3)?,
        label: r.get(4)?,
        note: r.get(5)?,
        cwd: r.get(6)?,
        profile: r.get(7)?,
        platform: r.get(8)?,
        runner: r.get(9)?,
        client_machine: r.get(10)?,
        client_label: r.get(11)?,
        os_user: r.get(12)?,
        secrets: col_json(r, 13)?,
        queued_at: col_time(r, 14)?,
        started_at: col_opt_time(r, 15)?,
        finished_at: col_opt_time(r, 16)?,
        state: col_enum(r, 17)?,
        exit_code: r.get(18)?,
        cancelled_by: r.get::<_, Option<String>>(19)?.filter(|b| !b.is_empty()),
        cancel_reason: r.get(20)?,
        peak_mem_mb: col_opt_u64(r, 21)?,
        peak_disk_mb: col_opt_u64(r, 22)?,
        cpu_held: cpu_held(r)?,
        zone: r.get(23)?,
        priority: r.get(24)?,
        rule: r.get(25)?,
        runner_os: r.get(26)?,
        ran_with: ran_with(r)?,
    })
}

fn record(conn: &Connection, job: JobRow) -> R<JobRecord> {
    let (c, id) = (job.key.client.clone(), job.key.job.0.clone());
    let mut stmt = conn.prepare(
        "SELECT ord, name, command, state, exit_code, started_at, finished_at, timeout_s \
         FROM step WHERE client_key = ?1 AND job_id = ?2 ORDER BY ord",
    )?;
    let steps = stmt
        .query_map([&c, &id], |r| {
            Ok(StepRow {
                ord: r.get(0)?,
                name: r.get(1)?,
                command: r.get(2)?,
                state: col_enum(r, 3)?,
                exit_code: r.get(4)?,
                started_at: col_opt_time(r, 5)?,
                finished_at: col_opt_time(r, 6)?,
                timeout_s: col_u64(r, 7)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let spec = conn.query_row(
        "SELECT resolved_json FROM job_spec WHERE client_key = ?1 AND job_id = ?2",
        [&c, &id],
        |r| {
            Ok(JobSpecRow {
                resolved_json: r.get(0)?,
            })
        },
    )?;
    let github = conn
        .query_row(
            "SELECT repository, workflow, job_name, run_id, attempt, \"ref\", actor, run_url \
             FROM github_run WHERE client_key = ?1 AND job_id = ?2",
            [&c, &id],
            |r| {
                Ok(GithubRunRow {
                    repository: r.get(0)?,
                    workflow: r.get(1)?,
                    job_name: r.get(2)?,
                    run_id: col_u64(r, 3)?,
                    attempt: col_opt_u64(r, 4)?,
                    git_ref: r.get(5)?,
                    actor: r.get(6)?,
                    run_url: r.get(7)?,
                })
            },
        )
        .optional()?;
    let log = conn
        .query_row(
            "SELECT path, bytes, updated_at FROM job_log WHERE client_key = ?1 AND job_id = ?2",
            [&c, &id],
            |r| {
                Ok(JobLogRow {
                    path: r.get(0)?,
                    bytes: col_u64(r, 1)?,
                    updated_at: col_time(r, 2)?,
                })
            },
        )
        .optional()?;
    Ok(JobRecord {
        job,
        steps,
        spec,
        github,
        log,
    })
}

pub(crate) fn job(conn: &Connection, key: &JobKey) -> R<Option<JobRecord>> {
    let row = conn
        .query_row(
            &format!("SELECT {JOB_COLUMNS} FROM job WHERE client_key = ?1 AND id = ?2"),
            [&key.client, &key.job.0],
            job_row,
        )
        .optional()?;
    row.map(|j| record(conn, j)).transpose()
}

pub(crate) fn oldest_run_start(conn: &Connection) -> R<Option<Timestamp>> {
    Ok(conn.query_row("SELECT MIN(started_at) FROM job", [], |r| {
        col_opt_time(r, 0)
    })?)
}

pub(crate) fn jobs(conn: &Connection, filter: &JobFilter) -> R<Vec<JobRecord>> {
    let rows = job_rows(conn, filter)?;
    rows.into_iter().map(|j| record(conn, j)).collect()
}

struct Selection {
    sql: String,
    args: Vec<Value>,
}

fn coded(code: &str) -> String {
    format!(
        "(cancel_reason = '{code}' OR substr(cancel_reason, 1, {0}) = '{code}: ')",
        code.len() + 2
    )
}

fn is_moved() -> String {
    format!(
        "(state IN {} AND COALESCE({}, 0))",
        final_list(),
        coded(MOVED_CODE)
    )
}

fn is_rejected() -> String {
    format!(
        "(state = '{}' AND COALESCE(substr(cancel_reason, 1, {}) = '{REJECTED_PREFIX}' AND NOT {}, 0))",
        JobState::Cancelled.text(),
        REJECTED_PREFIX.len(),
        coded(REJECTED_PREFIX)
    )
}

fn ended_as(ending: Ending) -> String {
    let moved = format!(
        "(state IN ('{}', '{}') AND {})",
        JobState::Cancelled.text(),
        JobState::Failed.text(),
        is_moved()
    );
    match ending {
        Ending::In(state) => format!(
            "state = '{}' AND NOT {moved} AND NOT {}",
            state.text(),
            is_rejected()
        ),
        Ending::Rejected => is_rejected(),
        Ending::Moved => moved,
    }
}

impl Selection {
    fn of(filter: &JobFilter) -> Selection {
        let mut all = Selection {
            sql: " FROM job WHERE 1 = 1".to_string(),
            args: Vec::new(),
        };
        let text = |v: &Option<String>| v.clone().map(Value::Text);
        let word = |v: Option<&'static str>| v.map(|v| Value::Text(v.to_string()));
        let moment = |v: Option<Timestamp>| v.map(|v| Value::Integer(time(v)));
        let ids = filter.jobs.as_ref().map(|jobs| {
            let ids: Vec<&str> = jobs.iter().map(|j| j.0.as_str()).collect();
            Value::Text(serde_json::json!(ids).to_string())
        });
        all.bind("client_key = ?", text(&filter.client));
        all.bind("client_key = ?", text(&filter.readable));
        all.bind("project = ?", text(&filter.project));
        all.bind("source = ?", word(filter.source.map(|s| s.text())));
        all.bind("label = ?", text(&filter.label));
        all.bind("profile = ?", text(&filter.profile));
        all.bind("state = ?", word(filter.state.map(|s| s.text())));
        all.bind("platform = ?", text(&filter.platform));
        all.bind("runner_name = ?", text(&filter.runner));
        all.bind("zone = ?", text(&filter.zone));
        all.bind("id IN (SELECT value FROM json_each(?))", ids);
        all.bind("queued_at >= ?", moment(filter.since));
        all.bind(
            "started_at IS NOT NULL AND (finished_at IS NULL OR finished_at >= ?)",
            moment(filter.ran_since),
        );
        all.bind(
            "started_at IS NOT NULL AND started_at <= ?",
            moment(filter.ran_until),
        );
        all.bind(
            "COALESCE(finished_at, queued_at) >= ?",
            moment(filter.ended_since),
        );
        let is = |wanted: bool| if wanted { "" } else { "NOT " };
        if filter.active_only {
            all.require(&format!("state NOT IN {}", final_list()));
        }
        if filter.final_only {
            all.require(&format!("+state IN {}", final_list()));
        }
        if let Some(slots) = filter.slots {
            all.require(&format!("{}instr(id, '{SLOT_MARK}')", is(slots)));
        }
        if let Some(moved) = filter.moved {
            all.require(&format!("{}{}", is(moved), is_moved()));
        }
        if let Some(ending) = filter.ending {
            all.require(&ended_as(ending));
        }
        all
    }

    fn require(&mut self, condition: &str) {
        self.sql.push_str(&format!(" AND {condition}"));
    }

    fn bind(&mut self, condition: &str, value: Option<Value>) {
        if let Some(value) = value {
            self.args.push(value);
            let place = format!("?{}", self.args.len());
            self.require(&condition.replace('?', &place));
        }
    }

    fn rows(
        &self,
        conn: &Connection,
        order: &str,
        offset: usize,
        limit: Option<usize>,
    ) -> R<Vec<JobRow>> {
        let bound = |n: usize| i64::try_from(n).unwrap_or(i64::MAX);
        let sql = format!(
            "SELECT {JOB_COLUMNS}{}{order} LIMIT {} OFFSET {}",
            self.sql,
            limit.map_or(-1, bound),
            bound(offset)
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt
            .query_map(params_from_iter(self.args.iter()), job_row)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    fn count(&self, conn: &Connection, what: &str) -> R<(u64, u64)> {
        let sql = format!("SELECT COUNT(*), COUNT({what}){}", self.sql);
        let args = params_from_iter(self.args.iter());
        Ok(conn.query_row(&sql, args, |r| Ok((col_u64(r, 0)?, col_u64(r, 1)?)))?)
    }
}

fn rows_by_end(conn: &Connection, all: &Selection, filter: &JobFilter) -> R<Vec<JobRow>> {
    let reach = filter.limit.map(|l| l.saturating_add(filter.offset));
    let mut rows = Vec::new();
    for (which, end) in [("NOT NULL", "finished_at"), ("NULL", "queued_at")] {
        let order = format!(
            " AND finished_at IS {which} \
             ORDER BY {end} DESC, id DESC, queued_at DESC, client_key DESC"
        );
        rows.extend(all.rows(conn, &order, 0, reach)?);
    }
    rows.sort_by(|a, b| b.end_order().cmp(&a.end_order()));
    rows.drain(..filter.offset.min(rows.len()));
    rows.truncate(filter.limit.unwrap_or(usize::MAX));
    Ok(rows)
}

pub(crate) fn job_rows(conn: &Connection, filter: &JobFilter) -> R<Vec<JobRow>> {
    let all = Selection::of(filter);
    if filter.by_end {
        return rows_by_end(conn, &all, filter);
    }
    if !filter.by_finish {
        let order = " ORDER BY queued_at DESC, client_key DESC, id DESC";
        return all.rows(conn, order, filter.offset, filter.limit);
    }
    let mut rows = all.rows(
        conn,
        " AND finished_at IS NOT NULL ORDER BY finished_at DESC, id DESC, client_key DESC",
        filter.offset,
        filter.limit,
    )?;
    let left = filter.limit.map(|l| l.saturating_sub(rows.len()));
    if left != Some(0) {
        let finished = match filter.offset {
            0 => 0,
            _ => all.count(conn, "finished_at")?.1,
        };
        let passed = usize::try_from(finished).unwrap_or(usize::MAX);
        rows.extend(all.rows(
            conn,
            " AND finished_at IS NULL ORDER BY queued_at DESC, id DESC, client_key DESC",
            filter.offset.saturating_sub(passed),
            left,
        )?);
    }
    Ok(rows)
}

pub(crate) fn job_page(conn: &Connection, filter: &JobFilter) -> R<JobPage> {
    let moved = format!("CASE WHEN {} THEN 1 END", is_moved());
    let (total, moved) = Selection::of(filter).count(conn, &moved)?;
    Ok(JobPage {
        rows: job_rows(conn, filter)?,
        total,
        moved,
    })
}

pub(crate) fn orders(conn: &Connection) -> R<Vec<OrderRow>> {
    let mut stmt = conn.prepare(
        "SELECT client_key, job_id, client_machine, spec_json, platform, \
         priority_hint, enqueued_at, state FROM \"order\" \
         ORDER BY enqueued_at, client_key, job_id",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok(OrderRow {
                key: JobKey {
                    client: r.get(0)?,
                    job: JobId(r.get(1)?),
                },
                client_machine: r.get(2)?,
                spec_json: r.get(3)?,
                platform: r.get(4)?,
                priority_hint: r.get(5)?,
                enqueued_at: col_time(r, 6)?,
                state: r.get(7)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub(crate) fn stats(conn: &Connection, query: &StatsQuery) -> R<Stats> {
    let filter = JobFilter {
        client: query.client.clone(),
        project: query.project.clone(),
        profile: query.profile.clone(),
        since: query.since,
        ..JobFilter::default()
    };
    let all = jobs(conn, &filter)?;
    Ok(compute_stats(&all, query))
}
