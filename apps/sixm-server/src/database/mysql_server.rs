//! A real MySQL or MariaDB server for the resources named in
//! `[database] mysql_resources`: their `mysql_*` calls go to it as written,
//! not translated for SQLite, so a website (a UCP) can share the data.
use super::typed::Cell;
use super::{Answer, DatabaseResult, Query, Settings, SqlValue, Ticket};
use mysql::consts::ColumnType;
use mysql::prelude::Queryable;
use std::time::Duration;

/// The file name a resource on MySQL gets in place of its SQLite file. No
/// SQLite file can have it: those end in `.db`.
pub(super) const FILE: &str = "@mysql";

/// One connection per worker, made when first needed and made again after
/// a failure.
#[derive(Default)]
pub(super) struct Link(Option<mysql::Conn>);

impl Link {
    pub(super) fn perform(&mut self, settings: &Settings, ticket: &Ticket) -> DatabaseResult<Answer> {
        if ticket.queries.iter().any(|q| !q.mysql) {
            return Err("this resource's database is on MySQL: use the mysql_ calls".into());
        }
        let conn = match &mut self.0 {
            Some(conn) => conn,
            empty => empty.insert(connect(settings)?),
        };
        let result = run(conn, settings, ticket);
        if result.is_err() {
            // Never reuse a connection in an uncertain state.
            if let Some(mut conn) = self.0.take() {
                let _ = conn.query_drop("ROLLBACK");
            }
        }
        result
    }
}

fn connect(settings: &Settings) -> DatabaseResult<mysql::Conn> {
    let url = settings.mysql.as_deref().ok_or("no MySQL server set")?;
    let opts = mysql::Opts::from_url(url).map_err(|_| "the MySQL address is not a mysql:// URL")?;
    let wait = Some(Duration::from_millis(settings.run_ms.max(1000)));
    let opts = mysql::OptsBuilder::from_opts(opts)
        .tcp_connect_timeout(Some(Duration::from_secs(5)))
        .read_timeout(wait)
        .write_timeout(wait)
        .init(vec!["SET time_zone = '+00:00'", "SET NAMES utf8mb4"]);
    mysql::Conn::new(opts).map_err(|e| format!("MySQL unavailable: {}", short(&e.to_string())))
}

fn short(s: &str) -> String {
    s.chars().take(240).filter(|c| !c.is_control()).collect()
}

fn run(conn: &mut mysql::Conn, settings: &Settings, ticket: &Ticket) -> DatabaseResult<Answer> {
    conn.query_drop("START TRANSACTION").map_err(|e| short(&e.to_string()))?;
    let mut result = Answer::Count(0);
    for query in &ticket.queries {
        result = one(conn, settings, query).map_err(|why| {
            let sql: String = query.sql.chars().take(80).map(|c| if c.is_control() { ' ' } else { c }).collect();
            format!("{why} [{sql}]")
        })?;
    }
    conn.query_drop("COMMIT").map_err(|e| format!("database commit outcome unknown; reconcile before retry ({})", short(&e.to_string())))?;
    Ok(if ticket.transaction { Answer::Committed } else { result })
}

/// `?` in order, and `@name` or `:name` for named values, outside quotes and
/// comments, become positional `?` with the values in that order. A value
/// not given is NULL, as with the SQLite side.
fn placeholders(sql: &str, query: &Query) -> (String, Vec<mysql::Value>) {
    let mut out = String::with_capacity(sql.len());
    let mut values = Vec::new();
    let mut positional = 0;
    let b = sql.as_bytes();
    let mut i = 0;
    let value = |key: &str| query.params.get(key).map_or(mysql::Value::NULL, to_mysql);
    while i < b.len() {
        let c = b[i];
        match c {
            b'\'' | b'"' | b'`' => {
                let start = i;
                i += 1;
                while i < b.len() {
                    if b[i] == b'\\' && c != b'`' { i += 2; continue; }
                    if b[i] == c {
                        if i + 1 < b.len() && b[i + 1] == c { i += 2; continue; }
                        break;
                    }
                    i += 1;
                }
                i = (i + 1).min(b.len());
                out.push_str(&sql[start..i]);
            }
            b'-' if b.get(i + 1) == Some(&b'-') => {
                let end = sql[i..].find('\n').map_or(b.len(), |n| i + n);
                out.push_str(&sql[i..end]);
                i = end;
            }
            b'#' => {
                let end = sql[i..].find('\n').map_or(b.len(), |n| i + n);
                out.push_str(&sql[i..end]);
                i = end;
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                let end = sql[i + 2..].find("*/").map_or(b.len(), |n| i + 2 + n + 2);
                out.push_str(&sql[i..end]);
                i = end;
            }
            b'?' => {
                positional += 1;
                values.push(value(&positional.to_string()));
                out.push('?');
                i += 1;
            }
            b'@' | b':' if b.get(i + 1).is_some_and(|n| n.is_ascii_alphabetic() || *n == b'_')
                // `:=` and `::` are not names, nor is `@@` (a system variable)
                && !(i > 0 && (b[i - 1] == b'@' || b[i - 1] == b':')) =>
            {
                let end = sql[i + 1..]
                    .find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
                    .map_or(b.len(), |n| i + 1 + n);
                let name = &sql[i + 1..end];
                if query.params.contains_key(name) {
                    values.push(value(name));
                    out.push('?');
                } else {
                    // A user variable (@total), not one of ours.
                    out.push_str(&sql[i..end]);
                }
                i = end;
            }
            _ => {
                let ch = sql[i..].chars().next().unwrap_or(' ');
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    (out, values)
}

fn to_mysql(v: &SqlValue) -> mysql::Value {
    match v {
        SqlValue::Null => mysql::Value::NULL,
        SqlValue::Integer(n) => mysql::Value::Int(*n),
        SqlValue::Real(n) => mysql::Value::Double(*n),
        SqlValue::Text(s) => mysql::Value::Bytes(s.clone().into_bytes()),
        SqlValue::Blob(b) => mysql::Value::Bytes(b.clone()),
    }
}

/// A column's value as the SQLite side gives it: booleans (TINYINT(1)) as
/// flags, DATETIME and TIMESTAMP as UTC milliseconds, decimals as numbers.
fn cell(column: &mysql::Column, value: mysql::Value) -> DatabaseResult<Cell> {
    use mysql::Value as V;
    let kind = column.column_type();
    Ok(match value {
        V::NULL => Cell::Plain(SqlValue::Null),
        V::Int(n) if kind == ColumnType::MYSQL_TYPE_TINY && column.column_length() == 1 => Cell::Flag(n != 0),
        V::UInt(n) if kind == ColumnType::MYSQL_TYPE_TINY && column.column_length() == 1 => Cell::Flag(n != 0),
        V::Int(n) => Cell::Plain(SqlValue::Integer(n)),
        V::UInt(n) => Cell::Plain(SqlValue::Integer(i64::try_from(n).map_err(|_| "number too large")?)),
        V::Float(n) => Cell::Plain(SqlValue::Real(n.into())),
        V::Double(n) => Cell::Plain(SqlValue::Real(n)),
        V::Date(y, mo, d, h, mi, s, us) => {
            if matches!(kind, ColumnType::MYSQL_TYPE_DATETIME | ColumnType::MYSQL_TYPE_TIMESTAMP | ColumnType::MYSQL_TYPE_DATETIME2 | ColumnType::MYSQL_TYPE_TIMESTAMP2) {
                if y == 0 {
                    // MySQL's zero date: no time at all.
                    Cell::Plain(SqlValue::Null)
                } else {
                    Cell::Plain(SqlValue::Integer(utc_ms(y.into(), mo.into(), d.into(), h.into(), mi.into(), s.into(), us)))
                }
            } else {
                Cell::Plain(SqlValue::Text(format!("{y:04}-{mo:02}-{d:02}")))
            }
        }
        V::Time(neg, days, h, mi, s, _) => {
            let hours = u32::from(h) + days * 24;
            Cell::Plain(SqlValue::Text(format!("{}{hours:02}:{mi:02}:{s:02}", if neg { "-" } else { "" })))
        }
        V::Bytes(bytes) => {
            if matches!(kind, ColumnType::MYSQL_TYPE_DECIMAL | ColumnType::MYSQL_TYPE_NEWDECIMAL) {
                let text = String::from_utf8_lossy(&bytes);
                match text.parse::<i64>() {
                    Ok(n) => Cell::Plain(SqlValue::Integer(n)),
                    Err(_) => Cell::Plain(SqlValue::Real(text.parse().map_err(|_| "bad decimal")?)),
                }
            } else {
                Cell::Plain(SqlValue::Text(String::from_utf8_lossy(&bytes).into_owned()))
            }
        }
    })
}

fn utc_ms(y: i64, mo: i64, d: i64, h: i64, mi: i64, s: i64, us: u32) -> i64 {
    // Days from 1970-01-01 (proleptic Gregorian).
    let (y2, m2) = if mo <= 2 { (y - 1, mo + 9) } else { (y, mo - 3) };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * m2 + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    ((days * 24 + h) * 60 + mi) * 60_000 + s * 1000 + i64::from(us / 1000)
}

fn one(conn: &mut mysql::Conn, settings: &Settings, query: &Query) -> DatabaseResult<Answer> {
    let (sql, values) = placeholders(&query.sql, query);
    let params = if values.is_empty() { mysql::Params::Empty } else { mysql::Params::Positional(values) };
    let mut result = conn.exec_iter(sql, params).map_err(|e| short(&e.to_string()))?;
    let flexible = matches!(query.kind.as_str(), "query" | "prepare" | "rawExecute");
    let columns = result.columns();
    let columns: Vec<mysql::Column> = columns.as_ref().to_vec();
    if columns.is_empty() {
        let changed = result.affected_rows() as i64;
        let new_id = result.last_insert_id().unwrap_or(0) as i64;
        drop(result);
        if flexible {
            return Ok(Answer::One(Some(vec![
                ("affectedRows".into(), Cell::Plain(SqlValue::Integer(changed))),
                ("insertId".into(), Cell::Plain(SqlValue::Integer(new_id))),
            ])));
        }
        return Ok(Answer::Count(match query.kind.as_str() {
            "insert" => new_id,
            "run" => changed,
            _ => return Err("use mysql_run for writes".into()),
        }));
    }
    if matches!(query.kind.as_str(), "run" | "insert") {
        return Err("mysql_run and mysql_insert return no rows".into());
    }
    let names: Vec<String> = columns.iter().map(|c| c.name_str().into_owned()).collect();
    let mut out = vec![];
    let mut left = settings.bytes;
    for row in result.by_ref() {
        let row = row.map_err(|e| short(&e.to_string()))?;
        if out.len() >= settings.rows {
            return Err("too many rows".into());
        }
        let mut line = vec![];
        for (i, value) in row.unwrap().into_iter().enumerate() {
            let len = match &value { mysql::Value::Bytes(b) => b.len(), _ => 8 };
            left = left.checked_sub(len + names[i].len() + 8).ok_or("answer too large")?;
            line.push((names[i].clone(), cell(&columns[i], value)?));
            if query.kind == "scalar" {
                break;
            }
        }
        out.push(line);
        if matches!(query.kind.as_str(), "scalar" | "one") {
            break;
        }
    }
    drop(result);
    Ok(match query.kind.as_str() {
        "scalar" => Answer::Scalar(out.pop().and_then(|mut r| r.pop()).map_or(Cell::Plain(SqlValue::Null), |(_, v)| v)),
        "prepare" if out.len() == 1 && names.len() == 1 => Answer::Scalar(out.pop().unwrap().pop().unwrap().1),
        "prepare" if out.len() <= 1 => Answer::One(out.pop()),
        "one" => Answer::One(out.pop()),
        _ => Answer::Rows(out),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    fn q(sql: &str, params: &[(&str, SqlValue)]) -> Query {
        Query {
            mysql: true,
            kind: "all".into(),
            sql: sql.into(),
            params: params.iter().map(|(k, v)| (k.to_string(), v.clone())).collect::<BTreeMap<_, _>>(),
        }
    }
    #[test]
    fn placeholders_keep_quotes_comments_and_user_variables() {
        let query = q(
            "SELECT '?', \"it''s ?\", `a?` FROM t WHERE a = ? AND b = @name AND c = :name -- ?\n AND d = @total AND e = ?",
            &[("1", SqlValue::Integer(1)), ("2", SqlValue::Integer(2)), ("name", SqlValue::Text("x".into()))],
        );
        let (sql, values) = placeholders(&query.sql, &query);
        assert_eq!(sql, "SELECT '?', \"it''s ?\", `a?` FROM t WHERE a = ? AND b = ? AND c = ? -- ?\n AND d = @total AND e = ?");
        assert_eq!(values.len(), 4);
        assert_eq!(values[0], mysql::Value::Int(1));
        assert_eq!(values[1], mysql::Value::Bytes(b"x".to_vec()));
        assert_eq!(values[3], mysql::Value::Int(2));
    }
    #[test]
    fn missing_values_are_null_and_assignments_stay() {
        let query = q("SET @a := ?; SELECT x::int, @@version", &[]);
        let (sql, values) = placeholders(&query.sql, &query);
        assert_eq!(sql, "SET @a := ?; SELECT x::int, @@version");
        assert_eq!(values, vec![mysql::Value::NULL]);
    }
    #[test]
    fn utc_matches_the_sqlite_side() {
        assert_eq!(utc_ms(1970, 1, 1, 0, 0, 0, 0), 0);
        assert_eq!(utc_ms(2000, 2, 29, 0, 0, 0, 200_000), 951_782_400_200);
        assert_eq!(utc_ms(1969, 12, 31, 23, 59, 59, 999_999), -1);
    }
}
