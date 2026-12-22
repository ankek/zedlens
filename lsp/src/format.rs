//! GitLens-compatible `${token}` templates (a subset).
//!
//! Supported forms: `${token}`, `${token|N?}` (truncate with an ellipsis),
//! `${token|N-}` (truncate and pad), `${'prefix'token'suffix'}` and unquoted
//! literal prefixes/suffixes such as `${author, }` or `${ • message}`. A prefix or
//! suffix is only emitted when the token's value is non-empty.

use chrono::{DateTime, Local};
use serde::Deserialize;

use crate::blame::Commit;

pub const DEFAULT_DATE_FORMAT: &str = "%Y-%m-%d %H:%M";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DateStyle {
    #[default]
    Relative,
    Absolute,
}

pub struct Ctx<'a> {
    pub commit: &'a Commit,
    /// Full commit message, when known; `message` falls back to the summary.
    pub message: Option<&'a str>,
    pub is_you: bool,
    pub now: i64,
    pub date_style: DateStyle,
    pub date_format: &'a str,
}

impl Ctx<'_> {
    fn ago_or_date(&self, t: i64) -> String {
        match self.date_style {
            DateStyle::Relative => relative(t, self.now),
            DateStyle::Absolute => absolute(t, self.date_format),
        }
    }

    fn ago_or_date_short(&self, t: i64) -> String {
        match self.date_style {
            DateStyle::Relative => relative_short(t, self.now),
            DateStyle::Absolute => absolute(t, self.date_format),
        }
    }
}

pub fn format(template: &str, ctx: &Ctx) -> String {
    let mut out = String::new();
    let mut rest = template;
    while let Some(i) = rest.find("${") {
        out.push_str(&rest[..i]);
        let after = &rest[i + 2..];
        match after.find('}') {
            Some(j) => {
                out.push_str(&render_expr(&after[..j], ctx));
                rest = &after[j + 1..];
            }
            None => {
                out.push_str(&rest[i..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

fn render_expr(expr: &str, ctx: &Ctx) -> String {
    let (body, options) = split_options(expr);

    let (prefix, rest) = if let Some(quoted) = body.strip_prefix('\'') {
        match quoted.find('\'') {
            Some(end) => (&quoted[..end], &quoted[end + 1..]),
            None => ("", body),
        }
    } else {
        let n = body.find(|c: char| c.is_alphanumeric()).unwrap_or(body.len());
        (&body[..n], &body[n..])
    };
    let n = rest.find(|c: char| !c.is_ascii_alphanumeric()).unwrap_or(rest.len());
    let name = &rest[..n];
    let mut suffix = &rest[n..];
    if suffix.len() >= 2 && suffix.starts_with('\'') && suffix.ends_with('\'') {
        suffix = &suffix[1..suffix.len() - 1];
    }

    let Some(mut value) = token(name, ctx) else {
        return String::new();
    };
    if value.is_empty() {
        return String::new();
    }
    if let Some((width, flag)) = options {
        value = apply_width(value, width, flag);
    }
    format!("{prefix}{value}{suffix}")
}

fn split_options(expr: &str) -> (&str, Option<(usize, char)>) {
    if let Some(i) = expr.rfind('|') {
        let opt = &expr[i + 1..];
        let digits = opt.bytes().take_while(|b| b.is_ascii_digit()).count();
        let flag = &opt[digits..];
        if digits > 0 && (flag.is_empty() || flag == "?" || flag == "-") {
            if let Ok(width) = opt[..digits].parse() {
                return (&expr[..i], Some((width, flag.chars().next().unwrap_or(' '))));
            }
        }
    }
    (expr, None)
}

fn apply_width(value: String, width: usize, flag: char) -> String {
    let len = value.chars().count();
    let mut v = if len > width {
        if width == 0 {
            String::new()
        } else {
            let mut s: String = value.chars().take(width - 1).collect();
            s.push('…');
            s
        }
    } else {
        value
    };
    if flag != '?' {
        let l = v.chars().count();
        if l < width {
            v.push_str(&" ".repeat(width - l));
        }
    }
    v
}

fn token(name: &str, ctx: &Ctx) -> Option<String> {
    let c = ctx.commit;
    let you = ctx.is_you || c.is_uncommitted();
    let author_name = if c.is_uncommitted() { "You" } else { c.author.as_str() };
    Some(match name {
        "author" => if you { "You".into() } else { c.author.clone() },
        "authorNotYou" => if you { String::new() } else { c.author.clone() },
        "authorFirst" => author_name.split_whitespace().next().unwrap_or("").into(),
        "authorLast" => author_name.split_whitespace().last().unwrap_or("").into(),
        "email" => if c.is_uncommitted() { String::new() } else { c.author_mail.clone() },
        "ago" | "authorAgo" => relative(c.author_time, ctx.now),
        "agoOrDate" | "authorAgoOrDate" => ctx.ago_or_date(c.author_time),
        "agoOrDateShort" | "authorAgoOrDateShort" => ctx.ago_or_date_short(c.author_time),
        "agoAndDate" => format!(
            "{} ({})",
            relative(c.author_time, ctx.now),
            absolute(c.author_time, ctx.date_format)
        ),
        "agoAndDateShort" => format!(
            "{} ({})",
            relative_short(c.author_time, ctx.now),
            absolute(c.author_time, ctx.date_format)
        ),
        "date" | "authorDate" => absolute(c.author_time, ctx.date_format),
        "committerAgo" => relative(c.committer_time, ctx.now),
        "committerAgoOrDate" => ctx.ago_or_date(c.committer_time),
        "committerAgoOrDateShort" => ctx.ago_or_date_short(c.committer_time),
        "committerDate" => absolute(c.committer_time, ctx.date_format),
        "message" => {
            if c.is_uncommitted() {
                "Uncommitted changes".into()
            } else {
                ctx.message.map(|m| m.trim().to_string()).unwrap_or_else(|| c.summary.clone())
            }
        }
        "summary" => if c.is_uncommitted() { "Uncommitted changes".into() } else { c.summary.clone() },
        "id" => if c.is_uncommitted() { "Working Tree".into() } else { c.short_sha().into() },
        "sha" => c.sha.clone(),
        _ => return None,
    })
}

fn plural(n: i64, unit: &str) -> String {
    if n == 1 {
        format!("1 {unit} ago")
    } else {
        format!("{n} {unit}s ago")
    }
}

/// "3 days ago"-style relative time.
pub fn relative(t: i64, now: i64) -> String {
    let secs = (now - t).max(0);
    let mins = secs / 60;
    let hours = secs / 3600;
    let days = secs / 86_400;
    if secs < 45 {
        "just now".into()
    } else if mins < 45 {
        plural(mins.max(1), "minute")
    } else if hours < 24 {
        plural(hours.max(1), "hour")
    } else if days < 7 {
        plural(days, "day")
    } else if days < 30 {
        plural(days / 7, "week")
    } else if days < 365 {
        plural((days / 30).max(1), "month")
    } else {
        plural(days / 365, "year")
    }
}

/// "3d ago"-style relative time.
pub fn relative_short(t: i64, now: i64) -> String {
    let secs = (now - t).max(0);
    let days = secs / 86_400;
    if secs < 45 {
        "now".into()
    } else if secs < 3600 {
        format!("{}m ago", (secs / 60).max(1))
    } else if secs < 86_400 {
        format!("{}h ago", secs / 3600)
    } else if days < 7 {
        format!("{days}d ago")
    } else if days < 30 {
        format!("{}w ago", days / 7)
    } else if days < 365 {
        format!("{}mo ago", (days / 30).max(1))
    } else {
        format!("{}y ago", days / 365)
    }
}

/// Formats an epoch-seconds time in local time with a strftime-like format.
/// An invalid format falls back to `DEFAULT_DATE_FORMAT` instead of panicking.
pub fn absolute(t: i64, fmt: &str) -> String {
    let Some(dt) = DateTime::from_timestamp(t, 0) else {
        return String::new();
    };
    let valid = !fmt.is_empty()
        && !chrono::format::StrftimeItems::new(fmt).any(|i| matches!(i, chrono::format::Item::Error));
    dt.with_timezone(&Local)
        .format(if valid { fmt } else { DEFAULT_DATE_FORMAT })
        .to_string()
}

/// Heatmap substitute for the hover (GitLens's age buckets):
/// "hot" for changes newer than `threshold_days`, "cold" otherwise, plus a
/// five-cell bar ranking the change against the file's other changes in the
/// same class (hotter = newer, colder = older).
pub fn age_badge(t: i64, all: &[i64], now: i64, threshold_days: u32) -> String {
    let threshold = now - threshold_days as i64 * 86_400;
    let hot = t >= threshold;
    let mut group: Vec<i64> = all.iter().copied().filter(|&x| (x >= threshold) == hot).collect();
    group.sort_unstable();
    group.dedup();
    let n = group.len();
    let pos = group.partition_point(|&x| x < t);
    let rank = if n <= 1 {
        4
    } else if hot {
        pos * 4 / (n - 1)
    } else {
        (n - 1 - pos.min(n - 1)) * 4 / (n - 1)
    };
    let cells = rank.min(4) + 1;
    format!("{} {}{}", if hot { "hot" } else { "cold" }, "▰".repeat(cells), "▱".repeat(5 - cells))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000;

    fn commit() -> Commit {
        Commit {
            sha: "abcdef1234567890abcdef1234567890abcdef12".into(),
            author: "Alice Example".into(),
            author_mail: "alice@example.com".into(),
            author_time: NOW - 3 * 86_400,
            committer_time: NOW - 2 * 3600,
            summary: "Fix the frobnicator so that it no longer explodes on empty input".into(),
            ..Default::default()
        }
    }

    fn ctx(c: &Commit) -> Ctx<'_> {
        Ctx {
            commit: c,
            message: None,
            is_you: false,
            now: NOW,
            date_style: DateStyle::Relative,
            date_format: DEFAULT_DATE_FORMAT,
        }
    }

    #[test]
    fn age_badges() {
        let day = 86_400;
        let all = [NOW - day, NOW - 10 * day, NOW - 80 * day, NOW - 200 * day, NOW - 900 * day];
        assert_eq!(age_badge(NOW - day, &all, NOW, 90), "hot ▰▰▰▰▰");
        assert_eq!(age_badge(NOW - 80 * day, &all, NOW, 90), "hot ▰▱▱▱▱");
        assert_eq!(age_badge(NOW - 900 * day, &all, NOW, 90), "cold ▰▰▰▰▰");
        assert_eq!(age_badge(NOW - 200 * day, &all, NOW, 90), "cold ▰▱▱▱▱");
        assert_eq!(age_badge(NOW, &[NOW], NOW, 90), "hot ▰▰▰▰▰");
    }

    #[test]
    fn gitlens_style_formats() {
        let c = commit();
        let s = format("${author, }${agoOrDate}${ • message|50?}", &ctx(&c));
        assert_eq!(
            s,
            "Alice Example, 3 days ago • Fix the frobnicator so that it no longer explodes…"
        );
        // Default code-lens title (settings::DEFAULT_RECENT_CHANGE_FORMAT).
        assert_eq!(format("${author}, ${agoOrDate}", &ctx(&c)), "Alice Example, 3 days ago");
    }

    #[test]
    fn prefix_suffix_dropped_when_empty() {
        let c = commit();
        let mut x = ctx(&c);
        x.is_you = true;
        assert_eq!(format("[${authorNotYou, }${id}]", &x), "[abcdef1]");
        assert_eq!(format("${'by 'author' at'} x", &x), "by You at x");
        assert_eq!(format("${'via 'pullRequest}end", &x), "end");
    }

    #[test]
    fn padding_and_truncation() {
        let c = commit();
        let x = ctx(&c);
        assert_eq!(format("${authorFirst|8-}|", &x), "Alice   |");
        assert_eq!(format("${author|5?}", &x), "Alic…");
        assert_eq!(format("${committerAgo} ${agoOrDateShort}", &x), "2 hours ago 3d ago");
    }

    #[test]
    fn uncommitted() {
        let mut c = commit();
        c.sha = crate::blame::UNCOMMITTED.into();
        c.author = "Not Committed Yet".into();
        let x = ctx(&c);
        assert_eq!(format("${author} ${id} ${message}", &x), "You Working Tree Uncommitted changes");
    }

    #[test]
    fn relative_times() {
        assert_eq!(relative(NOW, NOW), "just now");
        assert_eq!(relative(NOW - 120, NOW), "2 minutes ago");
        assert_eq!(relative(NOW - 3600, NOW), "1 hour ago");
        assert_eq!(relative(NOW - 86_400, NOW), "1 day ago");
        assert_eq!(relative(NOW - 15 * 86_400, NOW), "2 weeks ago");
        assert_eq!(relative(NOW - 65 * 86_400, NOW), "2 months ago");
        assert_eq!(relative(NOW - 800 * 86_400, NOW), "2 years ago");
    }

    #[test]
    fn absolute_dates() {
        // Mid-year timestamp, so the year is the same in every time zone.
        let t = 1_719_835_200; // 2024-07-01T12:00:00Z
        assert_eq!(absolute(t, "%Y"), "2024");
        // A trailing lone `%` is an invalid strftime item.
        assert_eq!(absolute(t, "%Y %"), absolute(t, DEFAULT_DATE_FORMAT));
    }
}
