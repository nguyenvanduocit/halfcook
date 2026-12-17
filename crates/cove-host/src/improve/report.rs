//! A report's files, fitted into one message: what gives way first when they are too big. Pure.

/// One file of a report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    pub name: String,
    pub bytes: Vec<u8>,
}

impl Part {
    #[must_use]
    pub fn text(name: &str, text: impl Into<String>) -> Part {
        Part {
            name: name.to_owned(),
            bytes: text.into().into_bytes(),
        }
    }
}

/// Parts that give way, in this order, when a report is too big: the oldest half of their lines goes, again and
/// again, then the whole part.
pub const TRIM_ORDER: [&str; 2] = ["cove-host.log", "transcript.txt"];

/// `parts` cut down until they and `fixed` other bytes hold at most `budget` bytes, with one line per part that
/// was cut, saying how much of it was kept. `Err` with the size left when cutting every part in [`TRIM_ORDER`]
/// is not enough.
pub fn fit(
    mut parts: Vec<Part>,
    fixed: usize,
    budget: usize,
) -> Result<(Vec<Part>, Vec<String>), usize> {
    let total = |parts: &[Part]| {
        parts
            .iter()
            .fold(fixed, |sum, p| sum.saturating_add(p.bytes.len()))
    };
    let before: Vec<usize> = parts.iter().map(|p| p.bytes.len()).collect();
    for name in TRIM_ORDER {
        while total(&parts) > budget {
            let Some(part) = parts
                .iter_mut()
                .find(|p| p.name == name && !p.bytes.is_empty())
            else {
                break;
            };
            part.bytes = newest_half(&part.bytes);
        }
    }
    let size = total(&parts);
    if size > budget {
        return Err(size);
    }
    let cut = parts
        .iter()
        .zip(before)
        .filter(|(p, was)| p.bytes.len() < *was)
        .map(|(p, was)| {
            format!(
                "{}: kept the newest {} of {} bytes to fit one message",
                p.name,
                p.bytes.len(),
                was
            )
        })
        .collect();
    Ok((parts, cut))
}

/// The newer half of `bytes`, starting at a line; empty when it is one line.
fn newest_half(bytes: &[u8]) -> Vec<u8> {
    let mid = bytes.len() / 2;
    let rest = bytes.get(mid..).unwrap_or_default();
    match rest.iter().position(|b| *b == b'\n') {
        Some(nl) => rest
            .get(nl.saturating_add(1)..)
            .unwrap_or_default()
            .to_vec(),
        None => Vec::new(),
    }
}
