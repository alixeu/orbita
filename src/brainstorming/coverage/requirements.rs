//! Source ranges are byte offsets into immutable user input. A child keeps its
//! enclosing line so that shared subjects, conditions and negation stay visible.
use super::*;

fn content(line: &str) -> &str {
    static PREFIX: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(?:[-*+]\s+|\d{1,3}[.)、]\s*)").unwrap());
    let line = line.trim();
    PREFIX.find(line).map_or(line, |m| line[m.end()..].trim())
}

fn fragments(line: &str) -> Vec<&str> {
    static SENTENCE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[；;。]|\.\s+").unwrap());
    static SERIES: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:、|，|,\s*(?:and\s+)?|\s+and\s+|\s+/\s+|以及|并且|和)").unwrap()
    });
    let mut children = Vec::new();
    for sentence in SENTENCE
        .split(line)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        // Preserve conditional rules as one obligation, including the list of
        // parameters of the consequent. Avoid splitting file names and paths.
        let lower = sentence.to_lowercase();
        let clause = lower
            .split_once(':')
            .map_or(lower.as_str(), |(_, s)| s.trim());
        let conditional = clause.starts_with("when ")
            || clause.starts_with("if ")
            || clause.starts_with('若')
            || clause.starts_with("如果");
        let series = sentence.contains('、')
            || sentence.matches(',').count() >= 2
            || sentence.matches('，').count() >= 2
            || sentence.matches(" and ").count() >= 2
            || sentence.matches(" / ").count() >= 2;
        if !conditional && series {
            let members: Vec<_> = SERIES
                .split(sentence)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            if members.len() >= 2 && members.iter().all(|s| s.chars().count() >= 2) {
                children.extend(members);
                continue;
            }
        }
        if let Some((first, second)) = sentence.split_once('，')
            && !conditional
            && second.chars().count() > 3
            && first.chars().count() > 3
            && (second.contains("前") || second.contains("后") || second.starts_with("再"))
        {
            children.push(first.trim());
            children.push(second.trim());
            continue;
        }
        children.push(sentence);
    }
    if children.len() < 2 {
        vec![line]
    } else {
        children
    }
}

pub(super) fn compound(text: &str) -> bool {
    text.lines().any(|line| fragments(content(line)).len() >= 3)
        || text
            .lines()
            .filter(|line| content(line).len() < line.trim().len())
            .take(3)
            .count()
            >= 3
}

pub(super) fn extract(text: &str) -> Vec<Value> {
    let mut goals = Vec::new();
    let mut background = false;
    for (n, raw) in text
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .enumerate()
    {
        if raw.starts_with('#') && raw.trim_start_matches('#').starts_with(' ') {
            background = matches!(
                raw.trim_start_matches('#').trim().to_lowercase().as_str(),
                "background" | "context" | "背景"
            );
            continue;
        }
        if background {
            continue;
        }
        let line = content(raw);
        if line.is_empty() {
            continue;
        }
        let parts = fragments(line);
        let parent = format!("g{}", n + 1);
        for (i, part) in parts.iter().enumerate() {
            let start = part.as_ptr() as usize - text.as_ptr() as usize;
            let id = if i == 0 {
                parent.clone()
            } else {
                format!("{parent}.{}", i + 1)
            };
            let mut goal = json!({"id":id,"text":part,"source_start":start,"source_end":start+part.len(),
                "priority":goals.len()+1,"owner":null,"counterexample":null,"evidence":null,"delivery":null,"status":"unmet"});
            if parts.len() > 1 {
                goal["source_group"] = json!(parent);
                goal["source_line"] = json!(line);
                goal["requires_example"] = json!(parts.len() >= 3);
            }
            goals.push(goal);
        }
    }
    if goals.is_empty() && !text.trim().is_empty() {
        goals.push(json!({"id":"g1","text":text,"source_start":0,"source_end":text.len(),"owner":null,"status":"unmet","priority":1}));
    }
    goals
}

// Only use this key for comparisons. Evidence must still occur byte-for-byte
// in the named document, including punctuation and spacing.
fn citation_key(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

// Keep inflections of a term, but don't match unrelated words merely because
// their first five letters agree (e.g. "discover" and "discount").
fn term_key(word: &str) -> &str {
    if word.is_ascii() && word.len() >= 5 {
        for suffix in ["ing", "ies", "ed", "es", "s", "y", "e"] {
            if let Some(stem) = word.strip_suffix(suffix)
                && stem.len() >= 4
            {
                return stem;
            }
        }
    }
    word
}

// A lexical anchor is a necessary check, not a verdict on the claim. Permit
// paraphrases to retain just one topic word or identifier. Match complete
// words (including short identifiers) rather than arbitrary substrings.
fn linked(source: &str, excerpt: &str) -> bool {
    static TERMS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"[\p{Han}\p{Hiragana}\p{Katakana}\p{Thai}]+|[\p{L}\p{M}\p{N}]+").unwrap()
    });
    static UNSEGMENTED: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[\p{Han}\p{Hiragana}\p{Katakana}\p{Thai}]").unwrap());
    static GENERIC: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:an|and|are|as|at|be|by|can|check|do|each|ensure|for|from|has|have|if|in|is|it|must|no|not|of|on|or|please|should|show|that|the|their|this|to|when|will|with|would|需要|应该|可以|必须|要求|能够|是否|没有|不能|不要)$").unwrap()
    });
    let source = source.to_lowercase();
    let excerpt = excerpt.to_lowercase();
    let words: std::collections::HashSet<_> = TERMS
        .find_iter(&excerpt)
        .map(|m| term_key(m.as_str()))
        .collect();
    TERMS.find_iter(&source).any(|term| {
        let word = term.as_str();
        if UNSEGMENTED.is_match(word) {
            // For scripts without explicit word boundaries use adjacent pairs.
            return word
                .char_indices()
                .zip(word.chars().skip(1))
                .any(|((i, a), b)| {
                    let pair = &word[i..i + a.len_utf8() + b.len_utf8()];
                    !GENERIC.is_match(pair) && excerpt.contains(pair)
                });
        }
        if word.chars().count() < 2
            || !word.chars().any(char::is_alphabetic)
            || GENERIC.is_match(word)
        {
            return false;
        }
        words.contains(term_key(word))
    })
}

// A quoted failure case may be the point of the example. Check the outcome,
// not the test input. Reject explicit denials in the relevant clause. A
// prohibition may be restated positively ("retain records"), but repeating
// the prohibited action as an instruction is not evidence of compliance.
fn contradicts(source: &str, outcome: &str) -> bool {
    static CLAUSES: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[。；，,;!?\n]|\.\s+").unwrap());
    static CONDITION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^(?:[^:：]*[:：]\s*)?(?:(?:if|when|unless)\b|如果|若)[^,，]+[,，]\s*")
            .unwrap()
    });
    static DENIAL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:\b(?:not|never|cannot|no|unsupported|unavailable|out of scope)\b|n['’]t\b|禁止|不要|不得|不能|不会|无法|并未|不再|不|没有)").unwrap()
    });
    let action_clause = CONDITION.replace(source, "");
    let prohibition = DENIAL.find(&action_clause);
    CLAUSES.split(outcome).any(|clause| {
        if !linked(source, clause) {
            return false;
        }
        match (prohibition, DENIAL.find(clause)) {
            (None, Some(_)) => true,
            (Some(negation), None) => {
                let action = action_clause[negation.end()..].trim_start();
                let first = action.split_whitespace().next().unwrap_or_default();
                if first.starts_with(|c: char| ('\u{3400}'..='\u{9fff}').contains(&c)) {
                    let verb: String = first.chars().take(2).collect();
                    clause.contains(&verb)
                } else {
                    linked(first, clause)
                }
            }
            _ => false,
        }
    })
}

pub(super) fn grounded(goal: &Value, row: &Value, files: &Value, rows: &Value) -> bool {
    let Some(quote) = row["evidence"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return false;
    };
    let Some(path) = row["delivery"].as_str() else {
        return false;
    };
    if !crate::array_items(files).any(|doc| {
        doc["path"] == path
            && doc["text"]
                .as_str()
                .is_some_and(|text| text.contains(quote))
    }) {
        return false;
    }
    let source = goal["text"].as_str().unwrap_or_default();
    let key = citation_key(quote);
    if key.is_empty()
        || citation_key(source).contains(&key)
        || !linked(source, quote)
        || row["counterexample"]
            .as_str()
            .is_some_and(|case| citation_key(case) == key)
    {
        return false;
    }
    if crate::array_items(rows).any(|other| {
        other["goal_id"] != goal["id"]
            && other["status"] == "met"
            && other["evidence"]
                .as_str()
                .is_some_and(|text| citation_key(text).contains(&key))
    }) {
        return false;
    }
    if goal["source_group"].is_string() && quote.chars().count() < 8 {
        return false;
    }
    if goal["requires_example"] == true {
        // The cited example has to contain the test case as well as a
        // consequence. A reviewer cannot just append a plausible outcome.
        let case = row["counterexample"].as_str().unwrap_or_default().trim();
        let Some((_, result)) = quote.split_once(case) else {
            return false;
        };
        if case.chars().count() < 2
            || result.chars().filter(|ch| ch.is_alphanumeric()).count() < 4
            || source.contains(case)
            || !linked(source, result)
            || contradicts(source, result)
        {
            return false;
        }
    } else if contradicts(source, quote) {
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(request: &str, excerpts: &[&str]) -> Vec<bool> {
        let goals = extract(request);
        assert_eq!(goals.len(), excerpts.len());
        let files = json!([{"path":"draft.md","text":excerpts.join(" ")}]);
        let rows = Value::Array(
            goals
                .iter()
                .zip(excerpts)
                .map(|(goal, quote)| {
                    json!({"goal_id":goal["id"],"delivery":"draft.md","evidence":quote,
                   "status":"met","counterexample":"All checked."})
                })
                .collect(),
        );
        goals
            .iter()
            .enumerate()
            .map(|(i, goal)| grounded(goal, &rows[i], &files, &rows))
            .collect()
    }

    #[test]
    fn separate_goals_need_relevant_excerpts_even_when_unique() {
        let request = "Discover opportunities.\nManage the portfolio.";
        for quotes in [
            ["A static menu is available.", "A static menu is available!"],
            ["A static menu is available.", "The sidebar shows settings."],
            ["Discover opportunities!", "MANAGE THE PORTFOLIO."],
        ] {
            assert_eq!(check(request, &quotes), [false, false], "{quotes:?}");
        }
        assert_eq!(
            check(
                request,
                &[
                    "Rank unseen opportunities by expected return.",
                    "The sidebar shows settings.",
                ]
            ),
            [true, false]
        );
        assert_eq!(
            check(
                request,
                &[
                    "A scanner discovers undervalued assets daily.",
                    "Rebalance the portfolio if weights drift.",
                ]
            ),
            [true, true]
        );
    }

    #[test]
    fn cosmetic_changes_cannot_recycle_an_otherwise_relevant_quote() {
        let request = "Monitor retries.\nLimit retries.";
        let quote = "Retries stop after three attempts.";
        assert_eq!(check("Monitor retries.", &[quote]), [true]);
        for variant in [
            "Retries stop after three attempts!",
            "RETRIES  stop after THREE attempts",
            "**Retries** stop after three attempts…",
            "Retries stop after three attempts. Log the failure.",
        ] {
            assert!(!check(request, &[quote, variant])[0], "{variant}");
        }
        assert_eq!(
            check(
                "记录重试。\n限制重试。",
                &["重试三次后停止。", "重试 三次后停止！"]
            ),
            [false, false]
        );
    }

    #[test]
    fn contrary_outcomes_do_not_prove_the_goal() {
        for (goal, quote) in [
            (
                "Discover opportunities.",
                "The scanner does not discover opportunities.",
            ),
            (
                "Manage the portfolio.",
                "Portfolio management is not supported.",
            ),
            ("Manage the portfolio.", "We won't rebalance the portfolio."),
            (
                "Discover opportunities.",
                "No opportunities can be discovered.",
            ),
            (
                "Manage the portfolio.",
                "Portfolio management is out of scope.",
            ),
            (
                "When no rule fits, discover opportunities.",
                "The scanner cannot discover opportunities.",
            ),
            ("管理投资组合。", "本系统不管理投资组合。"),
            ("Do not delete records.", "Delete records after one week."),
            ("不要删除记录。", "七天后删除记录。"),
            ("Discover opportunities.", "A discount applies today."),
            (
                "Check availability.",
                "Available themes are dark and light.",
            ),
        ] {
            assert_eq!(check(goal, &[quote]), [false], "{quote}");
        }
        for (goal, quote) in [
            (
                "Do not delete records.",
                "The audit log retains all records indefinitely.",
            ),
            (
                "Do not delete records.",
                "The audit log never deletes records.",
            ),
            ("不要删除记录。", "永久保留记录。"),
            (
                "Discover opportunities.",
                "When no rule fits, the scanner discovers new opportunities.",
            ),
            (
                "Manage the portfolio.",
                "Portfolio weights are rebalanced weekly.",
            ),
            (
                "When no official close is available, name the valuation source.",
                "The source is the official close as of 16:00. If missing, skip that holding. A has no target, B has 10 shares.",
            ),
        ] {
            assert_eq!(check(goal, &[quote]), [true], "{quote}");
        }
    }

    #[test]
    fn anchors_allow_multilingual_paraphrases_and_short_terms() {
        for (goal, quote) in [
            ("管理投资组合。", "每月重新平衡组合权重。"),
            (
                "Vérifier la disponibilité.",
                "La disponibilité est mesurée par minute.",
            ),
            (
                "Проверить резервирование.",
                "При сбое включается резервирование.",
            ),
            ("Check DNS.", "DNS resolves to the backup address."),
            ("记录错误", "错误入库"),
        ] {
            assert_eq!(check(goal, &[quote]), [true], "{goal}");
        }
        for (goal, quote) in [
            (
                "Please ensure availability.",
                "Please ensure the window opens.",
            ),
            ("Check DNS.", "Check the sidebar settings."),
            ("Log errors.", "The catalog lists prices."),
            ("记录错误", "固定菜单可用。"),
            ("需要记录错误", "需要固定菜单。"),
            (
                "When no rule fits, discover opportunities.",
                "A menu has no settings.",
            ),
        ] {
            assert_eq!(check(goal, &[quote]), [false], "{goal}");
        }
    }
}
