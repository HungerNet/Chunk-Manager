//! Turns stack traces into signatures that stay the same for the same bug, and guesses which mod
//! is involved.

use regex::Regex;
use sha2::{Digest, Sha256};
use std::sync::LazyLock;

const FRAMES: usize = 6;
const MAX_SUSPECTS: usize = 5;
const MAX_TITLE: usize = 200;

macro_rules! pattern {
    ($name:ident, $pattern:expr) => {
        static $name: LazyLock<Regex> =
            LazyLock::new(|| Regex::new($pattern).expect("the pattern is valid"));
    };
}

pattern!(
    FRAME,
    r"^\s*at (?:([^()\s]*)/)?/?([\w.$<>\-]+)\(([^)]*)\)(?:\s*~?\[([^\]]*)\])?"
);
// The class name has to end in one of these, or to start a line that belongs to a trace.
pattern!(
    EXCEPTION,
    r"^\s*(?:Caused by: |Suppressed: )?((?:[\w$]+\.)+[\w$]*(?:Exception|Error|Throwable|Crash)[\w$]*)(?::\s*(.*))?$"
);
pattern!(MIXIN, r"^([a-zA-Z]+)\$([a-z]{3}\d{3})\$(?:([\w\-]+)\$)?");
pattern!(MODULE, r"^TRANSFORMER/([\w\-]+)@");
pattern!(JAR, r"([\w.+\-]+)\.jar");
pattern!(GENERATED, r"[0-9a-f]{8}-[0-9a-f-]{27}|0x[0-9a-f]+|-?\d+");
pattern!(PATHS, r"(?:[A-Za-z]:)?[/\\][^\s:,]+");

/// Code that shows up in every trace, whoever caused it.
const PLATFORM: [&str; 32] = [
    "java.",
    "javax.",
    "jdk.",
    "sun.",
    "com.sun.",
    "net.minecraft.",
    "com.mojang.",
    "net.fabricmc.",
    "org.quiltmc.",
    "org.spongepowered.",
    "net.minecraftforge.",
    "net.neoforged.",
    "cpw.mods.",
    "org.bukkit.",
    "org.spigotmc.",
    "io.papermc.",
    "com.destroystokyo.",
    "ca.spottedleaf.",
    "com.ishland.",
    "me.jellysquid.",
    "net.caffeinemc.",
    "io.netty.",
    "it.unimi.",
    "io.reactivex.",
    "org.apache.",
    "org.slf4j.",
    "org.objectweb.",
    "com.google.",
    "com.llamalad7.",
    "net.jpountz.",
    "kotlin.",
    "scala.",
];
const PLATFORM_JARS: [&str; 16] = [
    "server",
    "minecraft",
    "paper",
    "purpur",
    "pufferfish",
    "folia",
    "spigot",
    "craftbukkit",
    "fabric",
    "forge",
    "neoforge",
    "quilt",
    "c2me",
    "lithium",
    "moonrise",
    "datafixerupper",
];
const PLATFORM_MODULES: [&str; 5] = ["minecraft", "forge", "neoforge", "fml_loader", "c2me"];

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Signature {
    pub hash: String,
    pub title: String,
    /// Mods or packages that appear in the trace. A hint, never proof.
    pub suspects: Vec<String>,
    pub has_trace: bool,
}

struct Frame<'a> {
    module: &'a str,
    /// Class and method.
    path: &'a str,
    jar: &'a str,
}

fn frames(text: &str) -> impl Iterator<Item = Frame<'_>> {
    text.lines().filter_map(|line| {
        let captures = FRAME.captures(line)?;
        let part = |index| {
            captures
                .get(index)
                .map_or("", |part: regex::Match<'_>| part.as_str())
        };

        Some(Frame {
            module: part(1),
            path: captures.get(2)?.as_str(),
            jar: part(4),
        })
    })
}

/// Removes everything that changes between two occurrences of the same bug.
fn normalize(text: &str) -> String {
    let text = PATHS.replace_all(text, "<path>");
    GENERATED.replace_all(&text, "#").into_owned()
}

fn shorten(text: &str) -> String {
    match text.char_indices().nth(MAX_TITLE) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_string(),
    }
}

impl Signature {
    /// `family` keeps the same trace apart when it means different things.
    pub fn of(family: &str, message: &str, text: &str) -> Self {
        let exceptions: Vec<(&str, &str)> = text
            .lines()
            .filter_map(|line| {
                let captures = EXCEPTION.captures(line)?;
                Some((
                    captures.get(1)?.as_str(),
                    captures.get(2).map_or("", |message| message.as_str()),
                ))
            })
            .collect();
        // The last cause is where it started, the ones before only wrap it.
        let cause_start = text.rfind("\nCaused by: ").map_or(0, |start| start + 1);
        let cause: Vec<String> = frames(&text[cause_start..])
            .take(FRAMES)
            .map(|frame| normalize(frame.path))
            .collect();
        let has_trace = !cause.is_empty();

        let mut digest = Sha256::new();
        digest.update(family);
        if has_trace {
            for (class, _) in &exceptions {
                digest.update([0]);
                digest.update(class);
            }
            for frame in &cause {
                digest.update([1]);
                digest.update(frame);
            }
        } else {
            digest.update([2]);
            digest.update(normalize(message));
        }

        let title = match exceptions.last() {
            Some((class, reason)) => {
                let class = class.rsplit('.').next().unwrap_or(class);
                match reason.is_empty() {
                    true => class.to_string(),
                    false => format!("{class}: {}", normalize(reason)),
                }
            }
            None => normalize(message),
        };

        Self {
            hash: hex::encode(&digest.finalize()[..16]),
            title: shorten(&title),
            suspects: suspects(text),
            has_trace,
        }
    }
}

fn suspects(text: &str) -> Vec<String> {
    let mut suspects: Vec<String> = Vec::new();
    for frame in frames(text) {
        if let Some(suspect) = suspect(&frame)
            && !suspects.contains(&suspect)
        {
            suspects.push(suspect);
        }
        if suspects.len() == MAX_SUSPECTS {
            break;
        }
    }

    suspects
}

fn suspect(frame: &Frame<'_>) -> Option<String> {
    // Mixins run inside Minecraft's classes, so only the method name tells whose they are.
    let method = frame.path.rsplit('.').next().unwrap_or_default();
    if let Some(captures) = MIXIN.captures(method) {
        let owner = captures.get(3)?.as_str();
        return (!PLATFORM_MODULES.contains(&owner)).then(|| owner.to_string());
    }

    if let Some(captures) = MODULE.captures(&format!("{}/", frame.module)) {
        let module = &captures[1];
        return (!PLATFORM_MODULES.contains(&module)).then(|| module.to_string());
    }

    // Obfuscated classes of Minecraft have no package.
    let is_platform = PLATFORM.iter().any(|prefix| frame.path.starts_with(prefix))
        || frame.path.matches('.').count() < 2;
    if is_platform {
        return None;
    }
    if let Some(captures) = JAR.captures(frame.jar) {
        let jar = &captures[1];
        let is_platform = PLATFORM_JARS
            .iter()
            .any(|platform| jar.to_lowercase().starts_with(platform));
        if !is_platform {
            return Some(jar.to_string());
        }
    }

    Some(
        frame
            .path
            .split('.')
            .take(3)
            .take_while(|part| part.starts_with(|first: char| first.is_ascii_lowercase()))
            .collect::<Vec<_>>()
            .join("."),
    )
    .filter(|package| !package.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    const TRACE: &str = "java.util.concurrent.CompletionException: net.minecraft.ReportedException: Exception generating new chunk
\tat java.base/java.util.concurrent.CompletableFuture.encodeThrowable(CompletableFuture.java:332)
Caused by: net.minecraft.ReportedException: Exception generating new chunk
\tat net.minecraft.server.level.ChunkMap.applyStep(ChunkMap.java:695)
Caused by: java.lang.NullPointerException: Cannot read field \"x\" of chunk 4711
\tat com.example.ores.OreFeature.lambda$place$3(OreFeature.java:81)
\tat com.example.ores.OreFeature.place(OreFeature.java:44)
\tat knot//net.minecraft.class_2975.method_12862(class_2975.java:23)
\t... 9 more";

    fn of(text: &str) -> Signature {
        Signature::of("generation", "message", text)
    }

    #[test]
    fn groups_the_same_bug() {
        let signature = of(TRACE);
        assert_eq!(
            signature.title,
            "NullPointerException: Cannot read field \"x\" of chunk #"
        );
        assert_eq!(signature.suspects, ["com.example.ores"]);
        assert!(signature.has_trace);

        let elsewhere = TRACE
            .replace("4711", "12")
            .replace(":81)", ":99)")
            .replace("$place$3", "$place$7");
        assert_eq!(of(&elsewhere).hash, signature.hash);

        let other_place = TRACE.replace("OreFeature.lambda", "TreeFeature.lambda");
        assert_ne!(of(&other_place).hash, signature.hash);
        assert_ne!(Signature::of("load", "message", TRACE).hash, signature.hash);
    }

    #[test]
    fn groups_messages_without_a_trace() {
        let of = |message| Signature::of("read", message, message);
        assert_eq!(
            of("Chunk [1, 2] stream is truncated: expected 5 but read 3").hash,
            of("Chunk [-7, 80] stream is truncated: expected 900 but read 12").hash
        );
        assert!(!of("Chunk [1, 2] stream is truncated").has_trace);
    }

    #[test]
    fn finds_mods_in_the_formats_of_each_loader() {
        for (frame, suspect) in [
            (
                "at TRANSFORMER/create@6.0.1/com.simibubi.create.Thing.run(Thing.java:1) ~[create.jar:?]",
                Some("create"),
            ),
            (
                "at TRANSFORMER/minecraft@1.21.1/net.minecraft.world.level.Level.x(Level.java:1) ~[?:?]",
                None,
            ),
            (
                "at com.example.plugin.Main.run(Main.java:1) ~[Terrain-Plugin-2.1.jar:?]",
                Some("Terrain-Plugin-2.1"),
            ),
            (
                "at knot//net.minecraft.class_2794.handler$zab000$some-mod$inject(class_2794.java:5)",
                Some("some-mod"),
            ),
            (
                "at net.minecraft.class_2794.redirect$bcd012$inject(class_2794.java:5)",
                None,
            ),
            (
                "at com.example.mod.Thing.run(Thing.java:1)",
                Some("com.example.mod"),
            ),
            ("at dfc$a.a(SourceFile:12)", None),
            ("at java.base/java.lang.Thread.run(Thread.java:1)", None),
            ("at com.ishland.c2me.rewrites.Thing.run(Thing.java:1)", None),
        ] {
            assert_eq!(
                suspects(&format!("\t{frame}")),
                suspect.into_iter().collect::<Vec<_>>(),
                "{frame}"
            );
        }
    }
}
