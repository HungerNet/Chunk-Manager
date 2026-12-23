//! Writes an issue report for the author of a mod, without anything private from the server.

use crate::{
    logs::classify::{Dimension, Family},
    store::{Cursor, Problem},
    verdict::Verdict,
};
use regex::{Captures, Regex};
use serde::Deserialize;
use std::{fmt::Write, net::Ipv6Addr, sync::LazyLock};

const MAX_TRACE_LINES: usize = 150;

macro_rules! pattern {
    ($name:ident, $pattern:expr) => {
        static $name: LazyLock<Regex> =
            LazyLock::new(|| Regex::new($pattern).expect("the pattern is valid"));
    };
}

pattern!(IPV4, r"\b\d{1,3}(?:\.\d{1,3}){3}\b");
pattern!(IPV6, r"[0-9A-Fa-f:]*:[0-9A-Fa-f:]*:[0-9A-Fa-f:.]*");
pattern!(
    UUID,
    r"(?i)\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b"
);
// Slashes inside words belong to the module names of stack frames.
pattern!(
    FOLDERS,
    r#"(^|[\s"'(\[=])(?:[A-Za-z]:)?[/\\](?:[^\s/\\:"']+[/\\])+"#
);

/// Names of everybody who joined the server lately, from its `usercache.json`.
pub fn player_names(user_cache: &[u8]) -> Vec<String> {
    #[derive(Deserialize)]
    struct User {
        name: String,
    }

    serde_json::from_slice::<Vec<User>>(user_cache)
        .unwrap_or_default()
        .into_iter()
        .map(|user| user.name)
        .filter(|name| !name.is_empty())
        .collect()
}

pub fn redact(text: &str, players: &[String]) -> String {
    let is_word = |character: Option<char>| {
        character.is_some_and(|character| character.is_alphanumeric() || character == '_')
    };

    let text = UUID.replace_all(text, "<uuid>");
    let text = IPV4.replace_all(&text, "<ip>");
    let text = IPV6.replace_all(&text, |captures: &Captures<'_>| {
        let found = captures.get(0).expect("a match has a text");
        let address = found.as_str().trim_end_matches('.');
        let is_inside_word = is_word(text[..found.start()].chars().next_back())
            || is_word(text[found.end()..].chars().next());
        match address.parse::<Ipv6Addr>() {
            Ok(_) if !is_inside_word => "<ip>".to_string(),
            _ => found.as_str().to_string(),
        }
    });
    let text = FOLDERS.replace_all(&text, "$1<path>/").into_owned();

    if players.is_empty() {
        return text;
    }
    // Longer names first, so that a name inside another one does not leave a part of it.
    let mut players: Vec<_> = players.iter().map(|name| regex::escape(name)).collect();
    players.sort_by_key(|name| std::cmp::Reverse(name.len()));
    match Regex::new(&format!(r"\b(?:{})\b", players.join("|"))) {
        Ok(names) => names.replace_all(&text, "<player>").into_owned(),
        Err(error) => {
            // Better no trace than one with names in it.
            tracing::warn!("failed to remove player names: {error}");
            "(left out, because player names could not be removed)".into()
        }
    }
}

fn describe(family: Family) -> &'static str {
    match family {
        Family::Load => "The chunk could not be loaded",
        Family::Read => "The stored data could not be read",
        Family::Content => "The stored data is incomplete or misplaced",
        Family::Save => "The chunk could not be saved",
        Family::Generation => "The chunk could not be generated",
        Family::Rewritten => "The server dropped or rewrote stored data",
        Family::Unknown => "An error that mentions the chunk",
        Family::Scan => "Damage in the region file",
    }
}

fn describe_verdict(verdict: Verdict) -> &'static str {
    match verdict {
        Verdict::NotOnDisk => "nothing is stored for this chunk",
        Verdict::GenerationFailed => "generation did not finish, no damage found",
        Verdict::ModRelated | Verdict::Healthy => "readable, no damage found",
        Verdict::Corrupted => "damaged",
        Verdict::Unsupported => "in a format that could not be checked",
    }
}

pub fn write(problem: &Problem, cursor: &Cursor, players: &[String]) -> String {
    let unknown = "unknown";
    let trace: Vec<&str> = problem.sample.lines().collect();
    let mut sample = trace[..trace.len().min(MAX_TRACE_LINES)].join("\n");
    if trace.len() > MAX_TRACE_LINES {
        sample.push_str(&format!("\n… {} more lines", trace.len() - MAX_TRACE_LINES));
    }
    // Only the players of this server are known, so nothing may come from another one.
    let (title, sample) = if problem.is_foreign {
        (
            describe(problem.family).to_string(),
            "(left out, because it may come from another server. It is there once the error happens again)"
                .to_string(),
        )
    } else {
        (redact(&problem.title, players), redact(&sample, players))
    };
    // A fence has to be longer than any inside of the text.
    let mut fence = "```".to_string();
    while sample.contains(&fence) {
        fence.push('`');
    }

    let mut lines = vec![
        format!(
            "- Minecraft: {}",
            cursor.minecraft.as_deref().unwrap_or(unknown)
        ),
        format!(
            "- Server software: {}",
            cursor.software.as_deref().unwrap_or(unknown)
        ),
        format!("- What happened: {}", describe(problem.family)),
        format!(
            "- Chunk: {}, {} in {}",
            problem.x,
            problem.z,
            problem
                .dimension
                .map_or("an unknown dimension", Dimension::id)
        ),
        format!(
            "- Occurrences in this chunk: {}, chunks with this error: {}",
            problem.count, problem.signature_chunks
        ),
    ];
    if let Some(verdict) = problem.verdict {
        lines.push(format!("- Stored data: {}", describe_verdict(verdict)));
    }
    if !problem.suspects.is_empty() {
        lines.push(format!(
            "- Appears in the trace: {}",
            problem.suspects.join(", ")
        ));
    }

    // The log is only kept once for all chunks of a server with the same error.
    let caption = if problem.signature_chunks > 1 {
        "Example from the log, which can be about another chunk with this error:"
    } else {
        "From the log:"
    };

    let mut report = String::new();
    let _ = write!(
        report,
        "## {}\n\n{}\n\n{caption}\n\n{fence}\n{sample}\n{fence}\n",
        title,
        lines.join("\n")
    );
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_private_details() {
        let players = player_names(br#"[{"name":"Steve"},{"name":"Steve_2","uuid":"x"}]"#);
        for (text, expected) in [
            ("Steve and Steve_2 left", "<player> and <player> left"),
            ("Steveson stayed", "Steveson stayed"),
            ("from /203.0.113.7:52100", "from /<ip>:52100"),
            ("from 2001:db8::7, ok", "from <ip>, ok"),
            ("id 069a79f4-44e9-4726-a5be-fca90e38aaf5", "id <uuid>"),
            (
                "in /home/container/world/region/r.0.0.mca",
                "in <path>/r.0.0.mca",
            ),
            (r"in C:\Users\me\r.0.0.mca", "in <path>/r.0.0.mca"),
        ] {
            assert_eq!(redact(text, &players), expected);
        }
    }

    #[test]
    fn keeps_stack_traces_readable() {
        for line in [
            "[12:34:56] [Server thread/ERROR]: Failed to load chunk 1,2",
            "\tat java.base/java.util.concurrent.CompletableFuture.run(CompletableFuture.java:3)",
            "\tat TRANSFORMER/create@6.0.1/com.simibubi.create.Thing.run(Thing.java:1) ~[create.jar:?]",
            "\tat knot//net.minecraft.class_2794.a(class_2794.java:5)",
            "Method Foo::add failed",
        ] {
            assert_eq!(redact(line, &[]), line);
        }
    }
}
