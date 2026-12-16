#[derive(Clone, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub enabled: bool,
    daily_backup: bool,
    rows: usize,
    bytes: usize,
    sql: usize,
    values: usize,
    statements: usize,
    run_ms: u64,
    wait_ms: u64,
    open: usize,
    file_bytes: u64,
    groups: BTreeMap<String, Vec<String>>,
    /// A MySQL or MariaDB server, `mysql://user:password@host:3306/database`,
    /// for the resources in `mysql_resources` (their `mysql_*` calls).
    mysql: Option<String>,
    mysql_resources: Vec<String>,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: true,
            daily_backup: true,
            rows: 1000,
            bytes: 1 << 20,
            sql: 16384,
            values: 250,
            statements: 64,
            run_ms: 2000,
            wait_ms: 5000,
            open: 64,
            file_bytes: 1 << 30,
            groups: Default::default(),
            mysql: None,
            mysql_resources: Vec::new(),
        }
    }
}
// By hand: the MySQL address carries a password.
impl std::fmt::Debug for Settings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Settings")
            .field("enabled", &self.enabled)
            .field("groups", &self.groups)
            .field("mysql", &self.mysql.as_ref().map(|_| "<set>"))
            .field("mysql_resources", &self.mysql_resources)
            .finish_non_exhaustive()
    }
}
fn name_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 96
        && s.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"_-".contains(&c))
        && !matches!(s, "con" | "aux" | "prn" | "nul")
        && !(s.len() == 4
            && (s.starts_with("com") || s.starts_with("lpt"))
            && s.as_bytes()[3].is_ascii_digit())
}
impl Settings {
    fn file(&self, name: &str) -> DatabaseResult<String> {
        if !self.enabled {
            return Err("database disabled".into());
        }
        if !name_ok(name) {
            return Err("use a lowercase resource name for the database".into());
        }
        if self.mysql.is_some() && self.mysql_resources.iter().any(|r| r == name) {
            return Ok(mysql_server::FILE.into());
        }
        let mut file = None;
        for (g, members) in &self.groups {
            if !name_ok(g) {
                return Err("bad database group".into());
            }
            if members.iter().any(|s| s == name) && file.replace(g).is_some() {
                return Err("multiple database groups".into());
            }
        }
        // Group names cannot collide with existing private files.
        Ok(file.map_or_else(|| format!("{name}.db"), |g| format!("group.{g}.db")))
    }
}
