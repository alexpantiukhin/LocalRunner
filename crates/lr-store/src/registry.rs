//! Join codes, key records and runners of `broker.db` (spec 3.8, 15.4).

use crate::codec::{
    col_enum, col_json, col_opt_time, col_opt_u64, col_time, col_u32, col_u64, int, json, opt_int,
    opt_time, time, StringSet, Text,
};
use crate::db::{not_found, write, Fail, R};
use crate::outbox::{self, RESULTS};
use lr_abstractions::{
    Join, JoinCodeRow, MachineKind, MachineRow, ReserveRow, Revoked, RunnerRow, RunnerState,
    StoreError, UnmanagedRow,
};
use lr_core::Timestamp;
use rusqlite::{params, Connection, OptionalExtension, Row};

const MACHINE: &str = "name, machine_id, kind, label, public_key, registered_at, last_seen, \
                       revoked_at";
const CODE: &str = "code_hash, kind, name, label, uses_left, issued_at, expires_at, redeemed_at, \
                    machine_name";
const RUNNER: &str = "name, machine_name, programs, platforms, tags, max_timeout_s, cache_max_mb, \
                      cache_used_mb, free_disk_mb, services, accept, last_seen, state, enforcement, \
                      version, environment, os, program_versions, core_score, bench";

fn machine_row(r: &Row<'_>) -> rusqlite::Result<MachineRow> {
    Ok(MachineRow {
        name: r.get(0)?,
        machine_id: r.get(1)?,
        kind: col_enum(r, 2)?,
        label: r.get(3)?,
        public_key: r.get(4)?,
        registered_at: col_time(r, 5)?,
        last_seen: col_opt_time(r, 6)?,
        revoked_at: col_opt_time(r, 7)?,
    })
}

fn code_row(r: &Row<'_>) -> rusqlite::Result<JoinCodeRow> {
    Ok(JoinCodeRow {
        code_hash: r.get(0)?,
        kind: col_enum(r, 1)?,
        name: r.get(2)?,
        label: r.get(3)?,
        uses_left: col_u32(r, 4)?,
        issued_at: col_time(r, 5)?,
        expires_at: col_time(r, 6)?,
        redeemed_at: col_opt_time(r, 7)?,
        machine_name: r.get(8)?,
    })
}

const RESERVE: &str = "name, mem_mb, cpu, tags, exclusive, taken_at, expires_at, slot";

fn reserve_row(r: &Row<'_>) -> rusqlite::Result<ReserveRow> {
    Ok(ReserveRow {
        name: r.get(0)?,
        mem_mb: col_u64(r, 1)?,
        cpu: col_u32(r, 2)?,
        tags: col_json(r, 3)?,
        exclusive: col_json(r, 4)?,
        taken_at: col_time(r, 5)?,
        expires_at: col_time(r, 6)?,
        slot: r.get(7)?,
    })
}

pub(crate) fn put_reserve(conn: &mut Connection, row: ReserveRow) -> R<()> {
    write(conn, |tx| {
        tx.execute(
            &format!("INSERT OR REPLACE INTO reserve ({RESERVE}) VALUES (?1,?2,?3,?4,?5,?6,?7,?8)"),
            params![
                row.name,
                int(row.mem_mb),
                row.cpu,
                json(&row.tags),
                json(&row.exclusive),
                time(row.taken_at),
                time(row.expires_at),
                row.slot
            ],
        )?;
        Ok(())
    })
}

pub(crate) fn drop_reserve(conn: &mut Connection, name: &str) -> R<bool> {
    write(conn, |tx| {
        Ok(tx.execute("DELETE FROM reserve WHERE name = ?1", [name])? > 0)
    })
}

pub(crate) fn reserves(conn: &Connection) -> R<Vec<ReserveRow>> {
    let mut stmt = conn.prepare(&format!("SELECT {RESERVE} FROM reserve ORDER BY name"))?;
    let rows = stmt
        .query_map([], reserve_row)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

const UNMANAGED: &str =
    "name, kind, dir, ttl_s, registered_at, last_hook_at, last_hook, label, freeze";

fn unmanaged_row(r: &Row<'_>) -> rusqlite::Result<UnmanagedRow> {
    Ok(UnmanagedRow {
        name: r.get(0)?,
        kind: r.get(1)?,
        dir: r.get(2)?,
        ttl_s: col_u64(r, 3)?,
        registered_at: col_time(r, 4)?,
        last_hook_at: col_opt_time(r, 5)?,
        last_hook: r.get(6)?,
        label: r.get(7)?,
        freeze: r.get(8)?,
    })
}

pub(crate) fn put_unmanaged(conn: &mut Connection, row: UnmanagedRow) -> R<()> {
    write(conn, |tx| {
        tx.execute(
            &format!(
                "INSERT OR REPLACE INTO unmanaged ({UNMANAGED}) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)"
            ),
            params![
                row.name,
                row.kind,
                row.dir,
                int(row.ttl_s),
                time(row.registered_at),
                opt_time(row.last_hook_at),
                row.last_hook,
                row.label,
                row.freeze
            ],
        )?;
        Ok(())
    })
}

pub(crate) fn drop_unmanaged(conn: &mut Connection, name: &str) -> R<bool> {
    write(conn, |tx| {
        Ok(tx.execute("DELETE FROM unmanaged WHERE name = ?1", [name])? > 0)
    })
}

pub(crate) fn unmanaged(conn: &Connection) -> R<Vec<UnmanagedRow>> {
    let mut stmt = conn.prepare(&format!("SELECT {UNMANAGED} FROM unmanaged ORDER BY name"))?;
    let rows = stmt
        .query_map([], unmanaged_row)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub(crate) fn touch_unmanaged(
    conn: &mut Connection,
    name: &str,
    at: Timestamp,
    event: &str,
) -> R<bool> {
    write(conn, |tx| {
        Ok(tx.execute(
            "UPDATE unmanaged SET last_hook_at = ?2, last_hook = ?3 WHERE name = ?1",
            params![name, time(at), event],
        )? > 0)
    })
}

fn accept_floors(r: &Row<'_>, idx: usize) -> rusqlite::Result<(Option<u64>, Option<u64>)> {
    let text: Option<String> = r.get(idx)?;
    let value = text.and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok());
    Ok(value.map_or((None, None), |v| {
        (v["min_mem_mb"].as_u64(), v["min_free_disk_mb"].as_u64())
    }))
}

fn runner_row(r: &Row<'_>) -> rusqlite::Result<RunnerRow> {
    let (accept_min_mem_mb, accept_min_free_disk_mb) = accept_floors(r, 10)?;
    Ok(RunnerRow {
        name: r.get(0)?,
        machine_name: r.get(1)?,
        programs: col_json(r, 2)?,
        platforms: col_json(r, 3)?,
        tags: col_json(r, 4)?,
        max_timeout_s: col_opt_u64(r, 5)?,
        cache_max_mb: col_u64(r, 6)?,
        cache_used_mb: col_u64(r, 7)?,
        free_disk_mb: col_u64(r, 8)?,
        services: col_json(r, 9)?,
        accept_min_mem_mb,
        accept_min_free_disk_mb,
        last_seen: col_opt_time(r, 11)?,
        state: col_enum(r, 12)?,
        enforcement: r.get(13)?,
        version: r.get(14)?,
        environment: r.get(15)?,
        os: r.get(16)?,
        program_versions: col_json(r, 17)?,
        core_score: col_opt_u64(r, 18)?,
        bench: col_opt_u64(r, 19)?.and_then(|v| u16::try_from(v).ok()),
    })
}

fn hub_label_taken(
    tx: &rusqlite::Transaction<'_>,
    label: &str,
    kind: MachineKind,
    name: &str,
) -> rusqlite::Result<bool> {
    if kind != MachineKind::Hub || label.is_empty() {
        return Ok(false);
    }
    Ok(tx
        .query_row(
            "SELECT 1 FROM machine WHERE revoked_at IS NULL AND kind = ?1 AND label = ?2              AND name <> ?3",
            params![kind.text(), label, name],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

pub(crate) fn issue_code(conn: &mut Connection, c: JoinCodeRow) -> R<()> {
    write(conn, |tx| {
        tx.execute(
            "DELETE FROM join_code WHERE uses_left = 0 OR expires_at <= ?1",
            [time(c.issued_at)],
        )?;
        let taken = tx
            .query_row(
                "SELECT 1 FROM join_code WHERE code_hash = ?1",
                [&c.code_hash],
                |_| Ok(()),
            )
            .optional()?;
        if taken.is_some() {
            return Err(Fail::Store(StoreError::Duplicate("join code".into())));
        }
        if let Some(label) = &c.label {
            if hub_label_taken(tx, label, c.kind, "")? {
                return Err(Fail::Store(StoreError::Duplicate(format!("label {label}"))));
            }
        }
        tx.execute(
            &format!("INSERT INTO join_code ({CODE}) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)"),
            params![
                c.code_hash,
                c.kind.text(),
                c.name,
                c.label,
                c.uses_left,
                time(c.issued_at),
                time(c.expires_at),
                opt_time(c.redeemed_at),
                c.machine_name
            ],
        )?;
        Ok(())
    })
}

pub(crate) fn join_code(conn: &Connection, hash: &str) -> R<Option<JoinCodeRow>> {
    Ok(conn
        .query_row(
            &format!("SELECT {CODE} FROM join_code WHERE code_hash = ?1"),
            [hash],
            code_row,
        )
        .optional()?)
}

pub(crate) fn join_codes(conn: &Connection) -> R<Vec<JoinCodeRow>> {
    let mut stmt = conn.prepare(&format!("SELECT {CODE} FROM join_code ORDER BY code_hash"))?;
    let rows = stmt
        .query_map([], code_row)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub(crate) fn redeem(conn: &mut Connection, join: Join) -> R<MachineRow> {
    write(conn, |tx| {
        let code = tx
            .query_row(
                &format!("SELECT {CODE} FROM join_code WHERE code_hash = ?1"),
                [&join.code_hash],
                code_row,
            )
            .optional()?
            .ok_or(Fail::Store(StoreError::CodeUnknown))?;
        let refuse = |e: StoreError| Err(Fail::Store(e));
        if join.at >= code.expires_at {
            return refuse(StoreError::CodeExpired);
        }
        if code.uses_left == 0 {
            return refuse(StoreError::CodeUsedUp);
        }
        if code.kind != join.machine.kind {
            return refuse(StoreError::CodeKindMismatch);
        }
        if code.name.as_ref().is_some_and(|n| *n != join.machine.name) {
            return refuse(StoreError::CodeNameMismatch);
        }
        let mut m = join.machine;
        if let Some(label) = &code.label {
            m.label = label.clone();
        }
        let taken = tx
            .query_row(
                "SELECT 1 FROM machine WHERE revoked_at IS NULL AND (name = ?1 OR public_key = ?2)",
                [&m.name, &m.public_key],
                |_| Ok(()),
            )
            .optional()?;
        if taken.is_some() {
            return refuse(StoreError::Duplicate(format!("machine {}", m.name)));
        }
        if hub_label_taken(tx, &m.label, m.kind, &m.name)? {
            return refuse(StoreError::Duplicate(format!("label {}", m.label)));
        }
        tx.execute(
            &format!(
                "INSERT INTO machine ({MACHINE}) VALUES (?1,?2,?3,?4,?5,?6,?7,?8) \
                 ON CONFLICT (name) DO UPDATE SET machine_id = excluded.machine_id, \
                 kind = excluded.kind, label = excluded.label, public_key = excluded.public_key, \
                 registered_at = excluded.registered_at, last_seen = excluded.last_seen, \
                 revoked_at = excluded.revoked_at"
            ),
            params![
                m.name,
                m.machine_id,
                m.kind.text(),
                m.label,
                m.public_key,
                time(m.registered_at),
                opt_time(m.last_seen),
                opt_time(m.revoked_at)
            ],
        )?;
        let left = code.uses_left - 1;
        tx.execute(
            "UPDATE join_code SET uses_left = ?2, machine_name = ?3, \
             redeemed_at = CASE WHEN ?2 = 0 THEN ?4 ELSE redeemed_at END WHERE code_hash = ?1",
            params![join.code_hash, left, m.name, time(join.at)],
        )?;
        Ok(m)
    })
}

pub(crate) fn machines(conn: &Connection) -> R<Vec<MachineRow>> {
    let mut stmt = conn.prepare(&format!("SELECT {MACHINE} FROM machine ORDER BY name"))?;
    let rows = stmt
        .query_map([], machine_row)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub(crate) fn machine_by_key(conn: &Connection, key: &str) -> R<Option<MachineRow>> {
    Ok(conn
        .query_row(
            &format!(
                "SELECT {MACHINE} FROM machine WHERE public_key = ?1 \
                 ORDER BY revoked_at IS NOT NULL, name LIMIT 1"
            ),
            [key],
            machine_row,
        )
        .optional()?)
}

pub(crate) fn touch_machine(conn: &mut Connection, name: &str, at: Timestamp) -> R<()> {
    let n = conn.execute(
        "UPDATE machine SET last_seen = ?2 WHERE name = ?1",
        params![name, time(at)],
    )?;
    if n == 0 {
        return Err(not_found(format!("machine {name}")));
    }
    Ok(())
}

pub(crate) fn revoke(conn: &mut Connection, name: &str, at: Timestamp) -> R<Revoked> {
    write(conn, |tx| {
        let n = tx.execute(
            "UPDATE machine SET revoked_at = COALESCE(revoked_at, ?2) WHERE name = ?1",
            params![name, time(at)],
        )?;
        if n == 0 {
            return Err(not_found(format!("machine {name}")));
        }
        let mut stmt = tx.prepare(
            "SELECT name FROM runner WHERE machine_name = ?1 AND state != 'removed' ORDER BY name",
        )?;
        let runners = stmt
            .query_map([name], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        drop(stmt);
        tx.execute(
            "UPDATE runner SET state = 'removed' WHERE machine_name = ?1",
            [name],
        )?;
        let outbox_removed = outbox::close(tx, RESULTS, name, None, None)?;
        Ok(Revoked {
            runners,
            outbox_removed,
        })
    })
}

pub(crate) fn upsert_runner(conn: &mut Connection, r: RunnerRow) -> R<()> {
    write(conn, |tx| {
        let machine = tx
            .query_row(
                "SELECT 1 FROM machine WHERE name = ?1",
                [&r.machine_name],
                |_| Ok(()),
            )
            .optional()?;
        if machine.is_none() {
            return Err(not_found(format!("machine {}", r.machine_name)));
        }
        let old: Option<(String, RunnerState)> = tx
            .query_row(
                "SELECT machine_name, state FROM runner WHERE name = ?1",
                [&r.name],
                |row| Ok((row.get(0)?, col_enum(row, 1)?)),
            )
            .optional()?;
        if let Some((owner, state)) = old {
            if owner != r.machine_name && state != RunnerState::Removed {
                return Err(Fail::Store(StoreError::Duplicate(format!(
                    "runner {}",
                    r.name
                ))));
            }
        }
        let accept =
            (r.accept_min_mem_mb.is_some() || r.accept_min_free_disk_mb.is_some()).then(|| {
                json(&serde_json::json!({
                    "min_mem_mb": r.accept_min_mem_mb,
                    "min_free_disk_mb": r.accept_min_free_disk_mb,
                }))
            });
        tx.execute(
            &format!(
                "INSERT INTO runner ({RUNNER}) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20) \
                 ON CONFLICT (name) DO UPDATE SET machine_name = excluded.machine_name, \
                 programs = excluded.programs, platforms = excluded.platforms, \
                 tags = excluded.tags, max_timeout_s = excluded.max_timeout_s, \
                 cache_max_mb = excluded.cache_max_mb, cache_used_mb = excluded.cache_used_mb, \
                 free_disk_mb = excluded.free_disk_mb, services = excluded.services, \
                 accept = excluded.accept, last_seen = excluded.last_seen, state = excluded.state, \
                 enforcement = excluded.enforcement, version = excluded.version, \
                 environment = excluded.environment, os = excluded.os, \
                 program_versions = excluded.program_versions, \
                 core_score = excluded.core_score, bench = excluded.bench"
            ),
            params![
                r.name,
                r.machine_name,
                json::<StringSet>(&r.programs),
                json::<StringSet>(&r.platforms),
                json::<StringSet>(&r.tags),
                opt_int(r.max_timeout_s),
                int(r.cache_max_mb),
                int(r.cache_used_mb),
                int(r.free_disk_mb),
                json(&r.services),
                accept,
                opt_time(r.last_seen),
                r.state.text(),
                r.enforcement,
                r.version,
                r.environment,
                r.os,
                json(&r.program_versions),
                opt_int(r.core_score),
                r.bench
            ],
        )?;
        Ok(())
    })
}

pub(crate) fn set_runner_state(
    conn: &mut Connection,
    name: &str,
    state: RunnerState,
    at: Timestamp,
) -> R<()> {
    let n = conn.execute(
        "UPDATE runner SET state = ?2, last_seen = ?3 WHERE name = ?1",
        params![name, state.text(), time(at)],
    )?;
    if n == 0 {
        return Err(not_found(format!("runner {name}")));
    }
    Ok(())
}

pub(crate) fn runners(conn: &Connection) -> R<Vec<RunnerRow>> {
    let mut stmt = conn.prepare(&format!("SELECT {RUNNER} FROM runner ORDER BY name"))?;
    let rows = stmt
        .query_map([], runner_row)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}
