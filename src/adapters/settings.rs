//! The fields of the settings form: read of the merged configuration, edit of `settings.toml`
//! that keeps its comments and order, and the backup, trial start marker and rollback of a save.
//! Also the write of the tokens into the environment file.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;
use std::path::PathBuf;

use serde_json::Value as Json;
use toml_edit::Array;
use toml_edit::DocumentMut;
use toml_edit::Entry;
use toml_edit::Item;
use toml_edit::TableLike;
use toml_edit::Value;

use crate::ports::Setting;

/// The exit code after which systemd starts Jarvis again.
pub const RESTART: u8 = 75;

/// The rollback reason when the trial start left no error text.
const CRASHED: &str = "start after save crashed";

/// The form fields in their groups, in the order of the form. No secret, path or URL is a field.
pub const FIELDS: [(&str, &[&str]); 9] = [
    (
        "Speech",
        &[
            "asr.vad_threshold",
            "asr.vad_min_silence_ms",
            "asr.early_commit_ms",
            "asr.endpoint_ms",
            "asr.max_utterance_ms",
        ],
    ),
    ("Voice", &["tts.voice", "tts.num_steps"]),
    ("System One", &["model.threshold", "model.commit_threshold"]),
    (
        "System Two",
        &[
            "openai.model",
            "openai.timeout_ms",
            "openai.max_output_tokens",
            "openai.max_tool_calls",
        ],
    ),
    (
        "Dialogs",
        &["dialog.max_turns", "dialog.timeout_s", "dialog.cancel"],
    ),
    ("Announce", &["announce.margin_ms", "announce.idle_wait_s"]),
    ("Habits", &["habits.half_life_days", "habits.min_score"]),
    ("Log", &["log.audio_days", "log.record_days"]),
    ("TV", &["tv"]),
];

/// The user file `settings.toml` beside the defaults `config`.
#[must_use]
pub fn user_file(config: &Path) -> PathBuf {
    config.with_file_name("settings.toml")
}

/// Each field of [`FIELDS`] with its value in the merged configuration `merged`, in the order of
/// [`FIELDS`], then the field `address.<entity>` of each key of `[address]` in the group `People`.
///
/// # Errors
///
/// `merged` has no value for a field.
pub fn read(merged: &toml::Table) -> anyhow::Result<Vec<Setting>> {
    let mut settings = Vec::new();
    for (group, names) in FIELDS {
        for &name in names {
            let value = field(merged, name).map_err(anyhow::Error::msg)?;
            settings.push(Setting {
                group,
                name: name.to_owned(),
                value: serde_json::to_value(value)?,
            });
        }
    }
    let addresses = merged.get("address").and_then(toml::Value::as_table);
    for (entity, value) in addresses.into_iter().flatten() {
        settings.push(Setting {
            group: "People",
            name: format!("address.{entity}"),
            value: serde_json::to_value(value)?,
        });
    }
    Ok(settings)
}

/// `text`, the text of `settings.toml`, with each field of `changes` set to its new value. Adds
/// the table and the key when `text` has none. All other text stays, also the comments. A new
/// value has the TOML type of the value in the merged configuration `merged`. A field
/// `address.<entity>` sets the form of address of a person in `[address]`.
///
/// # Errors
///
/// `text` is not TOML, a name is not in [`FIELDS`] or not in `merged`, a value does not fit
/// the TOML type of the merged value, or an address is not of a person or not a string. The
/// error names the field.
pub fn edit(
    text: &str,
    merged: &toml::Table,
    changes: BTreeMap<String, Json>,
) -> Result<String, String> {
    let mut document: DocumentMut = text.parse().map_err(|error| format!("{error}"))?;
    for (name, new) in changes {
        if let Some(entity) = name.strip_prefix("address.") {
            address(&mut document, &name, entity, &new)?;
            continue;
        }
        let kind = field(merged, &name)?;
        // `insert` would reset the decor of an existing key, so the entry keeps its comments. An
        // error drops the whole document, also a new empty entry.
        let slot = entry(&mut document, &name)?.or_insert(Item::None);
        *slot = converted(kind, slot.as_value(), &new)
            .map(Item::Value)
            .ok_or_else(|| format!("{name} needs a value of type {}", kind.type_str()))?;
    }
    Ok(document.to_string())
}

/// `text`, the text of `settings.toml`, with each dotted name of `urls`, for example
/// `plugins.plex.url`, set to its URL. Adds the tables and the key when `text` has none. All
/// other text stays.
///
/// # Errors
///
/// `text` is not TOML, or a table of a name is not a table. The error names the field.
pub fn edit_urls(text: &str, urls: &[(&str, &str)]) -> Result<String, String> {
    let mut document: DocumentMut = text.parse().map_err(|error| format!("{error}"))?;
    for (name, url) in urls {
        *entry(&mut document, name)?.or_insert(Item::None) = toml_edit::value(*url);
    }
    Ok(document.to_string())
}

/// The entry of the field `name` in `document`: a key of its tables, which it adds when
/// `document` has none, or a top-level key when `name` has no table.
///
/// # Errors
///
/// A table of `name` is not a table.
fn entry<'document>(
    document: &'document mut DocumentMut,
    name: &str,
) -> Result<Entry<'document>, String> {
    let (tables, key) = name.rsplit_once('.').unwrap_or(("", name));
    let mut table: &mut dyn TableLike = document.as_table_mut();
    for part in tables.split('.').filter(|part| !part.is_empty()) {
        table = (table.entry(part).or_insert_with(toml_edit::table))
            .as_table_like_mut()
            .ok_or_else(|| format!("{name} needs {part} to be a table"))?;
    }
    Ok(table.entry(key))
}

/// The table `table` of `document`, added when `document` has none.
///
/// # Errors
///
/// `table` is not a table. The error names the field `name`.
fn section<'document>(
    document: &'document mut DocumentMut,
    name: &str,
    table: &str,
) -> Result<&'document mut dyn TableLike, String> {
    document
        .entry(table)
        .or_insert_with(toml_edit::table)
        .as_table_like_mut()
        .ok_or_else(|| format!("{name} needs {table} to be a table"))
}

/// Sets the form of address of `entity` in `[address]` of `document` to the JSON string `new`,
/// and adds the table when `document` has none. An empty string is no value and overrides a default.
///
/// # Errors
///
/// `entity` is not a `person` entity, `new` is not a string, or `address` is not a table. The
/// error names the field `name`.
fn address(document: &mut DocumentMut, name: &str, entity: &str, new: &Json) -> Result<(), String> {
    if !entity.starts_with("person.") {
        return Err(format!("{name} is not the address of a person"));
    }
    let text = new
        .as_str()
        .ok_or_else(|| format!("{name} needs a value of type string"))?;
    let table = section(document, name, "address")?;
    match table.get_mut(entity).and_then(Item::as_value_mut) {
        Some(old) => {
            let decor = old.decor().clone();
            *old = Value::from(text);
            *old.decor_mut() = decor;
        }
        None => {
            table.insert(entity, toml_edit::value(text));
        }
    }
    Ok(())
}

/// The value of the field `name` in the merged configuration `merged`.
///
/// # Errors
///
/// `name` is not in [`FIELDS`] or not in `merged`. The error names the field.
fn field<'merged>(
    merged: &'merged toml::Table,
    name: &str,
) -> Result<&'merged toml::Value, String> {
    if !FIELDS.iter().any(|(_, names)| names.contains(&name)) {
        return Err(format!("{name} is not a settings field"));
    }
    let value = match name.split_once('.') {
        Some((table, key)) => merged.get(table).and_then(|table| table.get(key)),
        None => merged.get(name),
    };
    value.ok_or_else(|| format!("{name} is missing"))
}

/// `new` as a TOML value of the type of `kind`, in the layout of `old`, the value in the text, or
/// `None` when the kinds do not match. A JSON number for a float becomes a float.
fn converted(kind: &toml::Value, old: Option<&Value>, new: &Json) -> Option<Value> {
    let mut value = match (kind, new) {
        (toml::Value::Integer(_), Json::Number(number)) => number.as_i64().map(Value::from),
        (toml::Value::Float(_), Json::Number(number)) => number.as_f64().map(Value::from),
        (toml::Value::String(_), Json::String(string)) => Some(Value::from(string.as_str())),
        (toml::Value::Array(_), Json::Array(items)) => {
            let strings: Option<Vec<&str>> = items.iter().map(Json::as_str).collect();
            let layout = old.and_then(Value::as_array).cloned().unwrap_or_default();
            strings.map(|strings| Value::Array(restyled(&layout, &strings)))
        }
        _ => None,
    }?;
    if let Some(old) = old {
        *value.decor_mut() = old.decor().clone();
    }
    Some(value)
}

/// `strings` in the layout of `old`: its comments before `]`, its trailing comma, and the
/// comments of the item at each position that stays.
fn restyled(old: &Array, strings: &[&str]) -> Array {
    let mut array = old.clone();
    array.clear();
    for string in strings {
        array.push(*string);
    }
    for (index, item) in array.iter_mut().enumerate() {
        if let Some(before) = old.get(index) {
            *item.decor_mut() = before.decor().clone();
        }
    }
    array
}

/// The file `<config><suffix>`, for example the backup `<config>.bak`.
#[must_use]
pub fn beside(config: &Path, suffix: &str) -> PathBuf {
    let mut path = config.as_os_str().to_owned();
    path.push(suffix);
    PathBuf::from(path)
}

/// Removes the file at `path` when it exists.
///
/// # Errors
///
/// The file exists and cannot be removed.
fn removed(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Sets each variable of `entries` to its value in single quotes in the environment file `path`,
/// which it makes when it is missing, and keeps the other lines. Writes with a rename and the
/// mode 600, so that only the owner can read the tokens.
///
/// # Errors
///
/// A value has `'` or a line break, which a single-quoted value cannot hold, or the file cannot
/// be read or written. The error names the variable, not the value.
pub fn write_env(path: &Path, entries: &[(&str, &str)]) -> anyhow::Result<()> {
    quotable(entries)?;
    let text = match fs::read_to_string(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        text => text?,
    };
    // `tempfile` makes the temporary file with the mode 600, and the rename keeps it.
    crate::write_atomic(path, &env_text(&text, entries))
}

/// Checks that no value of `entries` has `'` or a line break, which a single-quoted value cannot
/// hold.
///
/// # Errors
///
/// A value has `'` or a line break. The error names the variable, not the value.
pub fn quotable(entries: &[(&str, &str)]) -> anyhow::Result<()> {
    let unquotable = |(_, value): &&(&str, &str)| value.contains(['\'', '\n', '\r']);
    if let Some((name, _)) = entries.iter().find(unquotable) {
        anyhow::bail!("{name} has ' or a line break");
    }
    Ok(())
}

/// `text`, the text of an environment file, with each variable of `entries` set to its value in
/// single quotes at the end, and the other lines in their order.
fn env_text(text: &str, entries: &[(&str, &str)]) -> String {
    let set = |line: &&str| {
        let name = line.split_once('=').map(|(name, _)| name);
        entries.iter().any(|&(entry, _)| name == Some(entry))
    };
    let kept = text.lines().filter(|line| !set(line)).map(str::to_owned);
    let new = entries
        .iter()
        .map(|(name, value)| format!("{name}='{value}'"));
    let lines: Vec<String> = kept.chain(new).collect();
    format!("{}\n", lines.join("\n"))
}

/// Removes `<config>.rollback`, so that the status has no rollback message after the next start.
///
/// # Errors
///
/// The file exists and cannot be removed.
pub fn clear_rollback(config: &Path) -> anyhow::Result<()> {
    Ok(removed(&beside(config, ".rollback"))?)
}

/// Starts with `config`. When `<config>.trying` exists, the trial start after a save failed or
/// crashed: puts `<config>.bak` back and keeps the reason in `<config>.rollback`. Else, when
/// `<config>.bak` exists, makes an empty `<config>.trying`: this start is the trial start.
///
/// # Errors
///
/// A file cannot be read, written, removed or renamed.
pub fn begin(config: &Path) -> anyhow::Result<()> {
    let (backup, trying) = (beside(config, ".bak"), beside(config, ".trying"));
    if trying.exists() {
        let error = fs::read_to_string(&trying)?;
        let reason = if error.is_empty() { CRASHED } else { &error };
        fs::write(beside(config, ".rollback"), reason)?;
        // Before the rename: a crash between them gives one more trial start, not a loop.
        fs::remove_file(&trying)?;
        fs::rename(&backup, config)?;
        tracing::error!("settings rolled back: {reason}");
    } else if backup.exists() {
        fs::write(&trying, "")?;
    }
    Ok(())
}

/// Ends the trial start of `config`: removes `<config>.trying`, then `<config>.bak`.
///
/// # Errors
///
/// A file exists and cannot be removed.
pub fn confirm(config: &Path) -> io::Result<()> {
    removed(&beside(config, ".trying"))?;
    removed(&beside(config, ".bak"))
}

/// Ends a trial start of `config` that a signal stopped before it was ready: removes
/// `<config>.trying` and keeps `<config>.bak`, so the next start tries the saved file again.
///
/// # Errors
///
/// The marker exists and cannot be removed.
pub fn cancel(config: &Path) -> io::Result<()> {
    removed(&beside(config, ".trying"))
}

/// Writes `error` to `<config>.trying` when it exists. Gives whether it exists, that is whether
/// the trial start failed.
#[must_use]
pub fn failed_trial(config: &Path, error: &str) -> bool {
    let trying = beside(config, ".trying");
    let exists = trying.exists();
    if exists {
        // An empty marker rolls back too, with the reason of a crash.
        let _ = fs::write(&trying, error);
    }
    exists
}

/// The exit code of a panic: [`RESTART`] during the trial start of `config`, else 101.
#[must_use]
pub fn panic_code(config: &Path) -> i32 {
    if beside(config, ".trying").exists() {
        i32::from(RESTART)
    } else {
        101
    }
}

/// The status message of the last rollback of `config`, when `<config>.rollback` exists.
#[must_use]
pub fn rolled_back(config: &Path) -> Option<String> {
    let reason = fs::read_to_string(beside(config, ".rollback")).ok()?;
    Some(format!("settings rolled back: {reason}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    use anyhow::Context;
    use serde_json::json;

    /// The `jarvis.toml` of the repository.
    const REPOSITORY: &str = include_str!("../../jarvis.toml");

    /// The changes that set `name` to `value`.
    fn change(name: &str, value: Json) -> BTreeMap<String, Json> {
        BTreeMap::from([(name.to_owned(), value)])
    }

    /// `text` as the merged configuration.
    fn merged(text: &str) -> toml::Table {
        toml::from_str(text).expect("the text is TOML")
    }

    /// The `edit` of `text` with the merged configuration [`REPOSITORY`].
    fn edited(text: &str, name: &str, value: Json) -> Result<String, String> {
        edit(text, &merged(REPOSITORY), change(name, value))
    }

    #[test]
    fn ac_12_9d_1_read_gives_the_fields_in_order_with_the_file_values() -> anyhow::Result<()> {
        let settings = read(&merged(REPOSITORY))?;
        let names: Vec<&str> = settings
            .iter()
            .map(|setting| setting.name.as_str())
            .collect();
        let expected: Vec<&str> = FIELDS
            .iter()
            .flat_map(|(_, names)| *names)
            .copied()
            .collect();
        assert_eq!(names, expected, "names in the order of FIELDS");
        assert!(
            names.iter().all(|name| !name.ends_with("_env")),
            "no secret in {names:?}"
        );
        let values: Json = settings.into_iter().map(|setting| setting.value).collect();
        let cancel = ["never mind", "cancel", "forget it", "stop"];
        let file = json!([
            0.65,
            60,
            100,
            600,
            8000,
            6,
            4,
            0.6,
            0.9,
            "gpt-5.4-mini",
            8000,
            150,
            5,
            3,
            15,
            cancel,
            300,
            30,
            14,
            2.0,
            30,
            90,
            ""
        ]);
        assert_eq!(values, file, "values of the file");
        Ok(())
    }

    #[test]
    fn ac_12_9d_2_edit_changes_only_that_line_and_keeps_its_comment() {
        let input = REPOSITORY.replace("endpoint_ms = 600", "endpoint_ms = 600 # end of speech");
        let changed = edited(&input, "asr.endpoint_ms", json!(700)).expect("valid change");
        let expected = input.replace("600 # end of speech", "700 # end of speech");
        assert_eq!(changed, expected, "only the endpoint_ms line differs");
    }

    #[test]
    fn ac_12_9d_2_edit_keeps_the_comments_inside_an_array() {
        let text = "[dialog]\ncancel = [\n    \"never mind\", # the usual\n    \"cancel\",\n    # more later\n]\n";
        let edited = edited(text, "dialog.cancel", json!(["stop", "cancel"]));
        let expected = "[dialog]\ncancel = [\n    \"stop\", # the usual\n    \"cancel\",\n    # more later\n]\n";
        assert_eq!(edited.as_deref(), Ok(expected));
    }

    #[test]
    fn ac_12_9d_3_edit_refuses_fields_outside_the_form() {
        for name in ["ha.url", "ha.token_env"] {
            let error = edited(REPOSITORY, name, json!("x")).expect_err("not a field");
            assert!(error.contains(name), "{error:?} names {name}");
        }
    }

    #[test]
    fn ac_12_9d_4_edit_keeps_the_toml_type() {
        let error =
            edited("", "asr.endpoint_ms", json!("700")).expect_err("a string for an integer");
        assert!(
            error.contains("asr.endpoint_ms"),
            "{error:?} names the field"
        );
        let changed = edited("", "habits.min_score", json!(3));
        assert_eq!(changed.as_deref(), Ok("[habits]\nmin_score = 3.0\n"));
    }

    /// AC-15.9b-1.
    #[test]
    fn ac_15_9b_1_read_gives_each_form_of_address_in_people() -> anyhow::Result<()> {
        let text = format!("{REPOSITORY}\n[address]\n\"person.ali\" = \"Lady Lang\"\n");
        let settings = read(&merged(&text))?;
        let expected = Setting {
            group: "People",
            name: "address.person.ali".to_owned(),
            value: json!("Lady Lang"),
        };
        assert_eq!(settings.last(), Some(&expected));
        Ok(())
    }

    /// AC-15.9b-2.
    #[test]
    fn ac_15_9b_2_edit_sets_removes_and_adds_the_form_of_address() {
        let name = "address.person.ali";
        let text = "[asr] # speech\n\n[address]\n\"person.ali\" = \"Lady Lang\" # Ali\n";
        let set = edited(text, name, json!("Mrs Lang"));
        assert_eq!(set, Ok(text.replace("Lady Lang", "Mrs Lang")));
        let emptied = edited(text, name, json!(""));
        assert_eq!(emptied, Ok(text.replace("Lady Lang", "")));
        let added = edited("[asr] # speech\n", name, json!("Mrs Lang"));
        let expected = "[asr] # speech\n\n[address]\n\"person.ali\" = \"Mrs Lang\"\n";
        assert_eq!(added.as_deref(), Ok(expected));
    }

    /// AC-15.9b-3.
    #[test]
    fn ac_15_9b_3_edit_refuses_an_address_of_no_person() {
        let name = "address.light.kitchen";
        let error = edited(REPOSITORY, name, json!("Lamp")).expect_err("not a person");
        assert!(error.contains(name), "{error:?} names {name}");
    }

    /// AC-12.9i-3.
    #[test]
    fn ac_12_9i_3_begin_after_a_failed_trial_puts_the_backup_back() -> anyhow::Result<()> {
        for (error, reason) in [("bind failed", "bind failed"), ("", CRASHED)] {
            let folder = tempfile::tempdir()?;
            let config = folder.path().join("jarvis.toml");
            fs::write(&config, "new")?;
            fs::write(beside(&config, ".bak"), "old")?;
            fs::write(beside(&config, ".trying"), error)?;
            begin(&config)?;
            assert_eq!(fs::read_to_string(&config)?, "old");
            assert_eq!(fs::read_to_string(beside(&config, ".rollback"))?, reason);
            let left = [".bak", ".trying"].map(|suffix| beside(&config, suffix).exists());
            assert_eq!(left, [false, false], "the backup and the marker are gone");
        }
        Ok(())
    }

    /// AC-27.5b-2.
    #[test]
    fn ac_27_5b_2_write_env_sets_quoted_values_with_the_mode_600() -> anyhow::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let folder = tempfile::tempdir()?;
        let env = folder.path().join("jarvis.env");
        fs::write(&env, "JARVIS_WEB_TOKEN=x\nHA_TOKEN='old'\n")?;
        fs::set_permissions(&env, fs::Permissions::from_mode(0o644))?;
        write_env(&env, &[("HA_TOKEN", "ha"), ("OPENAI_API_KEY", "sk")])?;
        let expected = "JARVIS_WEB_TOKEN=x\nHA_TOKEN='ha'\nOPENAI_API_KEY='sk'\n";
        assert_eq!(fs::read_to_string(&env)?, expected);
        assert_eq!(fs::metadata(&env)?.permissions().mode() & 0o777, 0o600);
        let missing = folder.path().join("missing.env");
        write_env(&missing, &[("HA_TOKEN", "ha")])?;
        assert_eq!(fs::read_to_string(&missing)?, "HA_TOKEN='ha'\n");
        Ok(())
    }

    /// AC-27.5b-2.
    #[test]
    fn ac_27_5b_2_write_env_refuses_a_quote_or_a_line_break() -> anyhow::Result<()> {
        let folder = tempfile::tempdir()?;
        let env = folder.path().join("jarvis.env");
        fs::write(&env, "HA_TOKEN='old'\n")?;
        for value in ["it's", "a\nb"] {
            let error = write_env(&env, &[("HA_TOKEN", value)]).err();
            let error = format!("{:#}", error.context("no error")?);
            assert!(
                error.contains("HA_TOKEN") && !error.contains(value),
                "{error}"
            );
        }
        assert_eq!(fs::read_to_string(&env)?, "HA_TOKEN='old'\n");
        Ok(())
    }
}
