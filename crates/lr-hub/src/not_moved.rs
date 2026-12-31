use lr_core::MismatchReason;

const MAIN_CAUSE_CHARS: usize = 100;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Why {
    pub(crate) short: String,
    pub(crate) full: String,
}

impl Why {
    pub(crate) fn whole(text: String) -> Why {
        Why {
            short: text.clone(),
            full: text,
        }
    }

    pub(crate) fn said(broker: &str, text: &str) -> Why {
        let text = text.replace('\n', " ");
        Why {
            short: format!("{broker}: {}", cut(&text)),
            full: format!("{broker}: {text}"),
        }
    }

    pub(crate) fn unfit(broker: &str, lead: &str, runners: &[(String, Vec<String>)]) -> Why {
        let Some((_, closest)) = runners.iter().min_by_key(|(_, reasons)| reasons.len()) else {
            return Why::said(broker, &format!("{lead}no runners"));
        };
        let main = closest.first().map_or("", String::as_str);
        let mut grouped: Vec<(&str, Vec<&str>)> = Vec::new();
        for (name, reasons) in runners {
            for reason in reasons {
                match grouped.iter_mut().find(|(r, _)| r == reason) {
                    Some((_, names)) => names.push(name),
                    None => grouped.push((reason, vec![name])),
                }
            }
        }
        let parts: Vec<String> = grouped
            .iter()
            .map(|(reason, names)| format!("{reason} ({})", names.join(", ")))
            .collect();
        Why {
            short: format!("{broker}: {lead}no runner fits: {}", cut(main)),
            full: format!("{broker}: {lead}{}", parts.join(" | ")),
        }
    }
}

fn cut(text: &str) -> String {
    match text.char_indices().nth(MAIN_CAUSE_CHARS) {
        Some((at, _)) => format!("{}...", &text[..at]),
        None => text.to_string(),
    }
}

pub(crate) fn refused_runners(detail: &str) -> Option<Vec<(String, Vec<String>)>> {
    let mut runners = Vec::new();
    for part in detail.split(" | ") {
        let (name, reasons) = part.split_once(": ")?;
        let reasons: Vec<String> = reasons.split("; ").map(str::to_string).collect();
        let unmanaged = MismatchReason::SlotsOnly.to_string();
        if !reasons.contains(&unmanaged) {
            runners.push((name.to_string(), reasons));
        }
    }
    Some(runners)
}

pub(crate) fn join(brokers: Vec<Why>) -> Option<Why> {
    if brokers.is_empty() {
        return None;
    }
    let (short, full): (Vec<String>, Vec<String>) =
        brokers.into_iter().map(|w| (w.short, w.full)).unzip();
    Some(Why {
        short: short.join("; "),
        full: full.join("\n"),
    })
}
