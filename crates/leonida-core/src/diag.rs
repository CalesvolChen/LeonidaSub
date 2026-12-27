use std::fmt::Write;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelHealth {
    Active,
    Degraded(String),
    Disabled(Vec<&'static str>),
}

impl ChannelHealth {
    pub fn format_short(&self) -> String {
        match self {
            Self::Active => "Active".to_string(),
            Self::Degraded(reason) => format!("Degraded ({reason})"),
            Self::Disabled(missing) => {
                if missing.is_empty() {
                    "Disabled".to_string()
                } else {
                    format!("Disabled (missing: {})", missing.join(", "))
                }
            }
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct DiagnosticReportInput {
    pub version: String,
    pub os_summary: String,
    pub host_loader: String,
    pub requested_backend: String,
    pub active_backend: String,
    pub backend_fallbacks: Vec<String>,
    pub ui_language: String,
    pub subtitle_language: String,
    pub channels: Vec<(String, String, ChannelHealth)>,
    pub anchor_rvas: Vec<(String, Option<u64>)>,
    pub probe_log_tail: Vec<String>,
    pub known_paths: Vec<(String, String)>,
    pub issues_url: String,
}

fn replace_case_insensitive_normalized(input: &str, needle: &str, replacement: &str) -> String {
    if needle.is_empty() {
        return input.to_string();
    }
    let norm_input: String = input
        .chars()
        .map(|c| {
            if c == '/' {
                '\\'
            } else {
                c.to_ascii_lowercase()
            }
        })
        .collect();
    let norm_needle: String = needle
        .chars()
        .map(|c| {
            if c == '/' {
                '\\'
            } else {
                c.to_ascii_lowercase()
            }
        })
        .collect();
    let trimmed_needle = norm_needle.trim_end_matches('\\');
    if trimmed_needle.is_empty() {
        return input.to_string();
    }

    let mut out = String::with_capacity(input.len());
    let mut cursor = 0;
    let in_bytes = input.as_bytes();
    let norm_bytes = norm_input.as_bytes();
    let n_bytes = trimmed_needle.as_bytes();

    if norm_input.len() != input.len() {
        return replace_known_charwise(input, trimmed_needle, replacement);
    }

    while cursor < norm_bytes.len() {
        if cursor + n_bytes.len() <= norm_bytes.len()
            && &norm_bytes[cursor..cursor + n_bytes.len()] == n_bytes
        {
            out.push_str(replacement);
            cursor += n_bytes.len();
        } else {
            let Some(ch) = input.get(cursor..).and_then(|s| s.chars().next()) else {
                break;
            };
            let len = ch.len_utf8();
            out.push_str(&input[cursor..cursor + len]);
            cursor += len;
        }
    }
    let _ = in_bytes;
    out
}

fn replace_known_charwise(input: &str, norm_needle: &str, replacement: &str) -> String {
    let needle_chars: Vec<char> = norm_needle.chars().collect();
    let in_chars: Vec<char> = input.chars().collect();
    let norm_chars: Vec<char> = in_chars
        .iter()
        .map(|&c| {
            if c == '/' {
                '\\'
            } else {
                c.to_ascii_lowercase()
            }
        })
        .collect();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < in_chars.len() {
        if i + needle_chars.len() <= norm_chars.len()
            && norm_chars[i..i + needle_chars.len()] == needle_chars[..]
        {
            out.push_str(replacement);
            i += needle_chars.len();
        } else {
            out.push(in_chars[i]);
            i += 1;
        }
    }
    out
}

fn scan_username_end(chars: &[char], start: usize) -> usize {
    let mut scan = start;
    let mut spaces = 0usize;
    while scan < chars.len()
        && !matches!(
            chars[scan],
            '\\' | '/'
                | ':'
                | '\t'
                | '\r'
                | '\n'
                | '"'
                | '\''
                | ','
                | ';'
                | ')'
                | ']'
                | '}'
                | '<'
                | '>'
                | '|'
                | '*'
                | '?'
                | '='
        )
    {
        if chars[scan] == ' ' {
            spaces += 1;
        }
        scan += 1;
    }
    let valid_boundary = scan == chars.len()
        || matches!(
            chars[scan],
            '\\' | '/' | '\r' | '\n' | '"' | '\'' | ',' | ';' | ')' | ']' | '}'
        );
    if scan > start && valid_boundary && spaces <= 2 && chars[scan - 1] != ' ' {
        return scan;
    }
    let mut end = start;
    while end < chars.len()
        && !matches!(
            chars[end],
            '\\' | '/'
                | ':'
                | ' '
                | '\t'
                | '\r'
                | '\n'
                | '"'
                | '\''
                | ','
                | ';'
                | ')'
                | ']'
                | '}'
                | '<'
                | '>'
                | '|'
                | '*'
                | '?'
                | '='
        )
    {
        end += 1;
    }
    end
}

fn scrub_user_home_prefix(text: &str, prefix: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let norm: Vec<char> = chars
        .iter()
        .map(|&c| {
            if c == '/' {
                '\\'
            } else {
                c.to_ascii_lowercase()
            }
        })
        .collect();
    let p_chars: Vec<char> = prefix
        .chars()
        .map(|c| {
            if c == '/' {
                '\\'
            } else {
                c.to_ascii_lowercase()
            }
        })
        .collect();

    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        if i + p_chars.len() <= norm.len() && norm[i..i + p_chars.len()] == p_chars[..] {
            let match_end = scan_username_end(&chars, i + p_chars.len());
            if match_end > i + p_chars.len() {
                out.push_str("<USER_HOME>");
                i = match_end;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn scrub_unc_users(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let norm: Vec<char> = chars
        .iter()
        .map(|&c| {
            if c == '/' {
                '\\'
            } else {
                c.to_ascii_lowercase()
            }
        })
        .collect();
    let users_tag: [char; 7] = ['\\', 'u', 's', 'e', 'r', 's', '\\'];
    let extended_unc: [char; 8] = ['\\', '\\', '?', '\\', 'u', 'n', 'c', '\\'];

    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        let host_start = if i + extended_unc.len() <= norm.len()
            && norm[i..i + extended_unc.len()] == extended_unc[..]
        {
            Some(i + extended_unc.len())
        } else if i + 2 < norm.len()
            && norm[i] == '\\'
            && norm[i + 1] == '\\'
            && norm[i + 2] != '\\'
            && norm[i + 2] != '?'
        {
            Some(i + 2)
        } else {
            None
        };
        if let Some(hs) = host_start {
            let mut h = hs;
            while h < norm.len()
                && (norm[h].is_ascii_alphanumeric() || matches!(norm[h], '-' | '_' | '.'))
            {
                h += 1;
            }
            if h > hs
                && h + users_tag.len() <= norm.len()
                && norm[h..h + users_tag.len()] == users_tag[..]
            {
                let user_start = h + users_tag.len();
                let end = scan_username_end(&chars, user_start);
                if end > user_start {
                    out.push_str("<USER_HOME>");
                    i = end;
                    continue;
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

const RESERVED_IDENTITY_WORDS: &[&str] = &[
    "user",
    "admin",
    "administrator",
    "temp",
    "tmp",
    "auto",
    "home",
    "root",
    "host",
    "guest",
    "default",
    "windows",
    "linux",
    "macos",
    "log",
    "dev",
    "mod",
    "mods",
    "data",
    "bin",
    "lib",
    "src",
    "test",
    "app",
    "game",
    "steam",
    "deck",
    "local",
    "public",
    "system",
    "desktop",
    "laptop",
    "server",
    "client",
    "work",
    "main",
    "player",
    "owner",
    "pc",
];

fn is_ascii_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn is_placeholder_token(chars: &[char], start: usize) -> Option<usize> {
    if chars.get(start) != Some(&'<') {
        return None;
    }
    let mut end = start + 1;
    let first = *chars.get(end)?;
    if !first.is_ascii_uppercase() {
        return None;
    }
    while end < chars.len() {
        let ch = chars[end];
        if ch == '>' {
            return Some(end + 1);
        }
        if !(ch.is_ascii_uppercase() || ch.is_ascii_digit() || ch == '_') {
            return None;
        }
        end += 1;
    }
    None
}

fn replace_ascii_word_ci(input: &str, needle: &str, replacement: &str) -> String {
    let trimmed = needle.trim();
    let needle_lower = trimmed.to_ascii_lowercase();
    let needle_norm: Vec<char> = needle_lower.chars().collect();
    if needle_norm.len() < 4 || RESERVED_IDENTITY_WORDS.contains(&needle_lower.as_str()) {
        return input.to_string();
    }
    let chars: Vec<char> = input.chars().collect();
    let norm: Vec<char> = chars.iter().map(|c| c.to_ascii_lowercase()).collect();
    let n_len = needle_norm.len();

    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < chars.len() {
        if let Some(placeholder_end) = is_placeholder_token(&chars, i) {
            out.extend(&chars[i..placeholder_end]);
            i = placeholder_end;
            continue;
        }
        if i + n_len <= norm.len() && norm[i..i + n_len] == needle_norm[..] {
            let left_ok = i == 0 || !is_ascii_word_char(chars[i - 1]);
            let right_ok = i + n_len == chars.len() || !is_ascii_word_char(chars[i + n_len]);
            if left_ok && right_ok {
                out.push_str(replacement);
                i += n_len;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn scrub_windows_drive_users(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let norm: Vec<char> = chars
        .iter()
        .map(|&c| {
            if c == '/' {
                '\\'
            } else {
                c.to_ascii_lowercase()
            }
        })
        .collect();
    let tag: [char; 8] = [':', '\\', 'u', 's', 'e', 'r', 's', '\\'];

    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        if i + 9 <= norm.len() && norm[i].is_ascii_alphabetic() && norm[i + 1..i + 9] == tag[..] {
            if out.ends_with("\\\\?\\") {
                out.truncate(out.len() - 4);
            }
            let end = scan_username_end(&chars, i + 9);
            if end > i + 9 {
                out.push_str("<USER_HOME>");
                i = end;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn sanitize_text_with_env(
    raw: &str,
    known_paths: &[(&str, &str)],
    env_paths: &[(&str, &str)],
    usernames: &[&str],
    hostnames: &[&str],
) -> String {
    let mut text = raw.to_string();
    let mut sorted: Vec<(&str, &str)> = known_paths
        .iter()
        .copied()
        .chain(env_paths.iter().copied())
        .filter(|(p, _)| !p.trim().is_empty())
        .collect();
    sorted.sort_by_key(|a| std::cmp::Reverse(a.0.len()));

    for (path, label) in sorted {
        let stripped = path
            .strip_prefix(r"\\?\")
            .or_else(|| path.strip_prefix("//?/"))
            .unwrap_or(path);
        let extended = format!(r"\\?\{stripped}");
        text = replace_case_insensitive_normalized(&text, &extended, label);
        text = replace_case_insensitive_normalized(&text, stripped, label);
    }

    text = scrub_unc_users(&text);
    text = scrub_windows_drive_users(&text);
    text = scrub_user_home_prefix(&text, "/Users/");
    text = scrub_user_home_prefix(&text, "/home/");
    for user in usernames {
        text = replace_ascii_word_ci(&text, user, "<USER>");
    }
    for host in hostnames {
        text = replace_ascii_word_ci(&text, host, "<HOST>");
    }
    text
}

pub fn sanitize_text(raw: &str, known_paths: &[(&str, &str)]) -> String {
    let env_entries: Vec<(String, &'static str)> = [
        ("USERPROFILE", "<USER_HOME>"),
        ("HOME", "<USER_HOME>"),
        ("LOCALAPPDATA", "<LOCALAPPDATA>"),
        ("TEMP", "<TEMP>"),
        ("TMP", "<TEMP>"),
    ]
    .into_iter()
    .filter_map(|(key, label)| {
        let val = std::env::var(key).ok()?;
        (!val.trim().is_empty()).then_some((val, label))
    })
    .collect();
    let env_refs: Vec<(&str, &str)> = env_entries
        .iter()
        .map(|(v, label)| (v.as_str(), *label))
        .collect();
    let push_env = |keys: &[&str], dst: &mut Vec<String>| {
        for key in keys {
            if let Ok(val) = std::env::var(key) {
                if !val.trim().is_empty() && !dst.iter().any(|s| s.eq_ignore_ascii_case(&val)) {
                    dst.push(val);
                }
            }
        }
    };
    let mut usernames = Vec::new();
    let mut hostnames = Vec::new();
    push_env(&["USERNAME"], &mut usernames);
    push_env(&["COMPUTERNAME"], &mut hostnames);
    #[cfg(unix)]
    {
        push_env(&["USER", "LOGNAME"], &mut usernames);
        push_env(&["HOSTNAME"], &mut hostnames);
    }
    let user_refs: Vec<&str> = usernames.iter().map(String::as_str).collect();
    let host_refs: Vec<&str> = hostnames.iter().map(String::as_str).collect();
    sanitize_text_with_env(raw, known_paths, &env_refs, &user_refs, &host_refs)
}

pub fn format_diagnostic_report(input: &DiagnosticReportInput) -> String {
    let path_refs: Vec<(&str, &str)> = input
        .known_paths
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let clean = |s: &str| sanitize_text(s, &path_refs);

    let mut out = String::new();
    let _ = writeln!(out, "LeonidaSub Diagnostic Report");
    let _ = writeln!(out, "============================");
    let _ = writeln!(out, "Version: {}", clean(&input.version));
    let _ = writeln!(out, "OS/Runtime: {}", clean(&input.os_summary));
    let _ = writeln!(out, "Host Loader: {}", clean(&input.host_loader));
    let _ = writeln!(
        out,
        "Backend: active={} (requested={})",
        clean(&input.active_backend),
        clean(&input.requested_backend)
    );
    if !input.backend_fallbacks.is_empty() {
        let _ = writeln!(out, "Backend Fallbacks:");
        for fb in &input.backend_fallbacks {
            let _ = writeln!(out, "  - {}", clean(fb));
        }
    }
    let _ = writeln!(
        out,
        "Languages: ui={} subtitle={}",
        clean(&input.ui_language),
        clean(&input.subtitle_language)
    );

    if !input.channels.is_empty() {
        let _ = writeln!(out);
        let _ = writeln!(out, "[Channels]");
        for (name, coverage, health) in &input.channels {
            let _ = writeln!(
                out,
                "  {name}: {} | {}",
                clean(coverage),
                clean(&health.format_short())
            );
        }
    }

    if !input.anchor_rvas.is_empty() {
        let _ = writeln!(out);
        let _ = writeln!(out, "[Anchors (RVA)]");
        for (name, rva) in &input.anchor_rvas {
            match rva {
                Some(offset) => {
                    let _ = writeln!(out, "  {name}: 0x{offset:X}");
                }
                None => {
                    let _ = writeln!(out, "  {name}: MISSING");
                }
            }
        }
    }

    if !input.probe_log_tail.is_empty() {
        let _ = writeln!(out);
        let _ = writeln!(out, "[Probe Log Tail]");
        for line in &input.probe_log_tail {
            let _ = writeln!(out, "  {}", clean(line));
        }
    }

    if !input.issues_url.is_empty() {
        let _ = writeln!(out);
        let _ = writeln!(out, "Issues: {}", clean(&input.issues_url));
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_scrubs_extended_mixed_case_and_unix_paths() {
        let raw = concat!(
            r"Error in \\?\c:\users\Alice\AppData\Local\Temp\x.log",
            " and ",
            r"C:/USERS/Bob/Desktop/file.txt",
            " and /Users/carol/Library/Logs/a.log",
            " and /home/dave/.local/share/PengVIn/mods",
            " game=",
            r"D:/Games/GTA6/mods/LeonidaSub/LeonidaSub.asi",
        );
        let out = sanitize_text(
            raw,
            &[
                (r"d:\games\gta6", "<GAME_DIR>"),
                (r"\\?\d:\games\gta6\mods", "<MODS_DIR>"),
            ],
        );
        assert!(!out.contains("Alice"), "{out}");
        assert!(!out.contains("Bob"), "{out}");
        assert!(!out.contains("carol"), "{out}");
        assert!(!out.contains("dave"), "{out}");
        assert!(!out.contains(r"\\?\"), "{out}");
        assert!(out.contains("<USER_HOME>"), "{out}");
        assert!(out.contains("<MODS_DIR>"), "{out}");
    }

    #[test]
    fn sanitize_scrubs_usernames_with_spaces() {
        let raw = r"Win: C:\Users\John Doe\AppData\Local\x.log and Mac: /Users/Jane Smith/Library/Logs/y.log";
        let out = sanitize_text(raw, &[]);
        assert!(!out.contains("John"), "{out}");
        assert!(!out.contains("Doe"), "{out}");
        assert!(!out.contains("Jane"), "{out}");
        assert!(!out.contains("Smith"), "{out}");
        assert!(out.contains(r"<USER_HOME>\AppData\Local\x.log"), "{out}");
        assert!(out.contains("<USER_HOME>/Library/Logs/y.log"), "{out}");

        let eol = r"Profile dir: C:\Users\John Doe";
        let eol_out = sanitize_text(eol, &[]);
        assert_eq!(eol_out, "Profile dir: <USER_HOME>");
    }

    #[test]
    fn sanitize_handles_unc_same_line_paths_env_dirs_and_identity_words() {
        let raw = concat!(
            r"UNC=\\FILESERVER\Users\Alice\Docs\a.log ",
            r"UNC2=//workstation-01/Users/John Doe/Desktop/b.txt ",
            r"EXT=\\?\UNC\nas01\Users\Bob\c.log ",
            r"LINE=C:\Users\Alice failed to open D:\foo\bar ",
            r"APP=D:\CustomLocal\LeonidaSub\cache.db ",
            r"TMP=E:\Scratch\tmp\diag.txt ",
            r"host=GAMINGPC user=PlayerOne short=ab prefix=PlayerOneExtra",
        );
        let out = sanitize_text_with_env(
            raw,
            &[],
            &[
                (r"D:\CustomLocal", "<LOCALAPPDATA>"),
                (r"E:\Scratch\tmp", "<TEMP>"),
            ],
            &["PlayerOne"],
            &["GAMINGPC"],
        );
        assert!(out.contains(r"UNC=<USER_HOME>\Docs\a.log"), "{out}");
        assert!(out.contains("UNC2=<USER_HOME>/Desktop/b.txt"), "{out}");
        assert!(out.contains(r"EXT=<USER_HOME>\c.log"), "{out}");
        assert!(
            out.contains(r"LINE=<USER_HOME> failed to open D:\foo\bar"),
            "{out}"
        );
        assert!(
            out.contains(r"APP=<LOCALAPPDATA>\LeonidaSub\cache.db"),
            "{out}"
        );
        assert!(out.contains(r"TMP=<TEMP>\diag.txt"), "{out}");
        assert!(out.contains("host=<HOST>"), "{out}");
        assert!(out.contains("user=<USER>"), "{out}");
        assert!(out.contains("prefix=PlayerOneExtra"), "{out}");

        let short_out = sanitize_text_with_env("user=ab host=xy", &[], &[], &["ab"], &["xy"]);
        assert_eq!(short_out, "user=ab host=xy");
    }

    #[test]
    fn sanitize_preserves_placeholders_and_reserved_or_short_words_while_scrubbing_real_names() {
        let raw = concat!(
            r"opened C:\Users\log\AppData\Local\LeonidaSub.probe.log ",
            "tmp=<TEMP> user=<USER> host=<HOST> home=<USER_HOME> ",
            "file=LeonidaSub.probe.log dev=1 mod=ok ",
            "real_user=Rakan peer=Alice machine=VICEBOX",
        );

        let with_reserved_user = sanitize_text_with_env(
            raw,
            &[],
            &[],
            &["user", "log", "temp"],
            &["host", "desktop"],
        );
        assert!(
            with_reserved_user.contains(r"<USER_HOME>\AppData\Local\LeonidaSub.probe.log"),
            "{with_reserved_user}"
        );
        assert!(
            with_reserved_user.contains("file=LeonidaSub.probe.log"),
            "{with_reserved_user}"
        );
        assert!(
            with_reserved_user.contains("tmp=<TEMP> user=<USER> host=<HOST> home=<USER_HOME>"),
            "{with_reserved_user}"
        );
        assert!(
            with_reserved_user.contains("dev=1 mod=ok"),
            "{with_reserved_user}"
        );

        let with_real_names =
            sanitize_text_with_env(raw, &[], &[], &["Rakan", "Alice"], &["VICEBOX"]);
        assert!(!with_real_names.contains("Rakan"), "{with_real_names}");
        assert!(!with_real_names.contains("Alice"), "{with_real_names}");
        assert!(!with_real_names.contains("VICEBOX"), "{with_real_names}");
        assert!(
            with_real_names.contains("real_user=<USER> peer=<USER> machine=<HOST>"),
            "{with_real_names}"
        );
        assert!(
            with_real_names.contains("tmp=<TEMP> user=<USER> host=<HOST> home=<USER_HOME>"),
            "{with_real_names}"
        );

        let placeholder_guarded = replace_ascii_word_ci("<CUSTOM> custom", "custom", "<USER>");
        assert_eq!(placeholder_guarded, "<CUSTOM> <USER>");
    }

    #[test]
    fn format_report_sanitizes_fields_and_lists_health_and_rvas() {
        let input = DiagnosticReportInput {
            version: "1.0.0".into(),
            os_summary: "Windows 11 x64".into(),
            host_loader: "ViceHook 0.30".into(),
            requested_backend: "auto".into(),
            active_backend: "dcomp".into(),
            backend_fallbacks: vec!["dcomp init failed -> layered".into()],
            ui_language: "zh-Hans".into(),
            subtitle_language: "zh-Hans".into(),
            channels: vec![
                ("radio".into(), "zh-Hans".into(), ChannelHealth::Active),
                (
                    "npc".into(),
                    "en".into(),
                    ChannelHealth::Degraded("no bone fn".into()),
                ),
                (
                    "police".into(),
                    "zh-Hans".into(),
                    ChannelHealth::Disabled(vec!["g_PoliceScanner"]),
                ),
            ],
            anchor_rvas: vec![
                ("g_RadioManager_slot".into(), Some(0x1234AB)),
                ("GetBoneWorldPos".into(), None),
            ],
            probe_log_tail: vec![r"opened C:\Users\SecretUser\Documents\a.sqlite".into()],
            known_paths: vec![],
            issues_url: "https://github.com/example/LeonidaSub/issues".into(),
        };
        let report = format_diagnostic_report(&input);
        assert!(report.contains("0x1234AB"));
        assert!(report.contains("MISSING"));
        assert!(report.contains("Active"));
        assert!(report.contains("Degraded (no bone fn)"));
        assert!(report.contains("Disabled (missing: g_PoliceScanner)"));
        assert!(!report.contains("SecretUser"));
        assert!(report.contains("<USER_HOME>"));
    }
}
