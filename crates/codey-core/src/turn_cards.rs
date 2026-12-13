//! Shared data model and parsing for interactive choice/question cards
//! (native agent `QuestionRequest` RPCs such as Claude `AskUserQuestion` /
//! Codex `item/tool/requestUserInput`, and explicit bracketed `[1]` headless
//! fallbacks).

use std::collections::HashMap;

use agl::protocol::QuestionItem;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChoiceOption {
    /// Original label shown in the prompt, e.g. `"1"`, `"2"`, `"A"`.
    pub key: String,
    /// Display text with leading key and `(Recommended)` markers stripped.
    pub text: String,
    /// Optional verbatim option label (used when replying to native agent
    /// `QuestionRequest` RPCs such as Claude `AskUserQuestion` or Codex `requestUserInput`).
    pub raw_label: Option<String>,
    /// Optional subtitle/explanation for this option.
    pub description: Option<String>,
    /// Whether this option was marked recommended.
    pub recommended: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChoiceQuestion {
    /// Optional native question id/key (for `session.answer` replies).
    pub id: Option<String>,
    /// Optional short section chip (e.g. Claude `header` / Codex `header`).
    pub header: Option<String>,
    pub prompt: String,
    pub options: Vec<ChoiceOption>,
    pub multi_select: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChoiceCardData {
    /// Optional markdown intro before the first question.
    pub prefix_markdown: String,
    /// Optional markdown outro after the last question's options.
    pub suffix_markdown: String,
    /// One or more questions with selectable options.
    pub questions: Vec<ChoiceQuestion>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct ChoiceAnswer {
    /// Selected option indices (0-based) for this question.
    pub selected: Vec<usize>,
    /// Optional free-text "Other" answer for this question.
    pub custom: String,
}

impl ChoiceAnswer {
    pub fn is_answered(&self) -> bool {
        !self.selected.is_empty() || !self.custom.trim().is_empty()
    }
}

const MAX_CHOICE_OPTIONS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OptionKeyStyle {
    /// `[1]`, `- [1]`, `* [A]` (Antigravity `ask_question` headless fallback).
    BracketedNumber,
    BracketedLetter,
}

struct ParsedOptionLine {
    style: OptionKeyStyle,
    /// 1-based ordinal (`1` for `1`/`A`, `2` for `2`/`B`, ...).
    ordinal: usize,
    key: String,
    text: String,
    recommended: bool,
}

fn strip_markdown_emphasis_wrapper(s: &str) -> &str {
    let s = s.trim();
    for delim in ["**", "__"] {
        if let Some(inner) = s.strip_prefix(delim).and_then(|r| r.strip_suffix(delim)) {
            let inner = inner.trim();
            if !inner.is_empty() && !inner.contains(delim) {
                return inner;
            }
        }
    }
    s
}

fn clean_question_prompt(line: &str) -> String {
    let mut s = line.trim();
    while let Some(rest) = s.strip_prefix('#') {
        s = rest.trim_start();
    }
    if let Some(rest) = s.strip_prefix('>') {
        s = rest.trim_start();
    }
    strip_markdown_emphasis_wrapper(s).trim().to_string()
}

fn strip_recommended_marker(raw: &str) -> (String, bool) {
    let mut s = raw.trim().to_string();
    let mut recommended = false;

    const PREFIXES: &[&str] = &[
        "(recommended)",
        "（recommended）",
        "[recommended]",
        "**(recommended)**",
        "**recommended**",
        "(推荐)",
        "（推荐）",
        "[推荐]",
        "**(推荐)**",
        "**（推荐）**",
        "**推荐**",
        "⭐",
    ];
    loop {
        let lower = s.to_lowercase();
        let mut matched = false;
        for prefix in PREFIXES {
            if lower.starts_with(prefix) {
                let cut = prefix.len();
                if s.is_char_boundary(cut) {
                    s = s[cut..]
                        .trim_start_matches(|c: char| c.is_whitespace() || matches!(c, ':' | '：' | '-' | '—'))
                        .to_string();
                    recommended = true;
                    matched = true;
                    break;
                }
            }
        }
        if !matched {
            break;
        }
    }

    const SUFFIXES: &[&str] = &[
        "(recommended)",
        "（recommended）",
        "[recommended]",
        "**(recommended)**",
        "(推荐)",
        "（推荐）",
        "[推荐]",
        "**(推荐)**",
        "**（推荐）**",
    ];
    loop {
        let lower = s.to_lowercase();
        let mut matched = false;
        for suffix in SUFFIXES {
            if lower.ends_with(suffix) {
                let cut = s.len().saturating_sub(suffix.len());
                if s.is_char_boundary(cut) {
                    s = s[..cut].trim_end().to_string();
                    recommended = true;
                    matched = true;
                    break;
                }
            }
        }
        if !matched {
            break;
        }
    }

    (s.trim().to_string(), recommended)
}

fn parse_option_line(line: &str) -> Option<ParsedOptionLine> {
    let trimmed = line.trim_start();
    if trimmed.is_empty() {
        return None;
    }
    let after_bullet = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
        .or_else(|| trimmed.strip_prefix("• "))
        .or_else(|| trimmed.strip_prefix("+ "))
        .map(str::trim_start)
        .unwrap_or(trimmed);

    let candidate = if let Some(rest) = after_bullet.strip_prefix("**")
        && let Some(close) = rest.find("**")
    {
        let key_part = &rest[..close];
        let tail = rest[close + 2..].trim_start();
        if key_part.len() <= 5 && !tail.is_empty() {
            format!("{key_part} {tail}")
        } else {
            after_bullet.to_string()
        }
    } else {
        after_bullet.to_string()
    };
    let s = candidate.as_str();

    // Only match explicit bracketed `[1] ...` or `[A] ...` options (avoid markdown links `[1](url)` and checkboxes `[x]`).
    // Plain `1. ...` / `A. ...` Markdown lists are intentionally NOT heuristically converted to choice cards.
    if let Some(rest) = s.strip_prefix('[')
        && let Some(close) = rest.find(']')
    {
        let key = &rest[..close];
        let after = &rest[close + 1..];
        if !after.starts_with('(') {
            let after_trimmed = after.trim_start_matches(|c: char| {
                c.is_whitespace() || matches!(c, '.' | ')' | ':' | '：' | '、')
            });
            if !after_trimmed.is_empty() && key.len() == 1 {
                let ch = key.chars().next()?;
                if ('1'..='8').contains(&ch) {
                    let (text, recommended) = strip_recommended_marker(after_trimmed);
                    if !text.is_empty() {
                        return Some(ParsedOptionLine {
                            style: OptionKeyStyle::BracketedNumber,
                            ordinal: (ch as u8 - b'0') as usize,
                            key: ch.to_string(),
                            text,
                            recommended,
                        });
                    }
                } else if ('A'..='H').contains(&ch) {
                    let (text, recommended) = strip_recommended_marker(after_trimmed);
                    if !text.is_empty() {
                        return Some(ParsedOptionLine {
                            style: OptionKeyStyle::BracketedLetter,
                            ordinal: (ch as u8 - b'A' + 1) as usize,
                            key: ch.to_string(),
                            text,
                            recommended,
                        });
                    }
                }
            }
        }
    }

    None
}

fn prompt_is_multi_select(prompt: &str) -> bool {
    let lower = prompt.to_lowercase();
    const CUES: &[&str] = &[
        "多选",
        "一个或多个",
        "一项或多项",
        "multi-select",
        "multiselect",
        "select all",
        "choose all",
        "multiple choice",
        "pick all",
        "select multiple",
    ];
    CUES.iter().any(|cue| lower.contains(cue))
}

fn option_looks_like_question(text: &str) -> bool {
    let trimmed = text.trim().trim_end_matches(|c: char| {
        c.is_whitespace() || matches!(c, '*' | '_' | '"' | '\'' | '”' | '’' | '」' | '』')
    });
    trimmed.ends_with('?') || trimmed.ends_with('？')
}

/// Parse an assistant message that uses Antigravity's explicit bracketed
/// `ask_question` headless fallback (`- [1] (Recommended) ...` / `- [2] ...`)
/// into an interactive [`ChoiceCardData`].
///
/// Ordinary numbered/lettered Markdown lists (`1. ...`, `A. ...`) are never
/// converted into choice cards; structured questions come from native agent
/// `AgentEvent::QuestionRequest` events.
pub fn extract_choice_card_from_text(text: &str) -> Option<ChoiceCardData> {
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() < 2 {
        return None;
    }

    let mut in_fence = vec![false; lines.len()];
    let mut fence_delim: Option<char> = None;
    for (i, line) in lines.iter().enumerate() {
        let t = line.trim_start();
        if let Some(delim) = fence_delim {
            in_fence[i] = true;
            if (delim == '`' && t.starts_with("```")) || (delim == '~' && t.starts_with("~~~")) {
                fence_delim = None;
            }
        } else if t.starts_with("```") {
            in_fence[i] = true;
            fence_delim = Some('`');
        } else if t.starts_with("~~~") {
            in_fence[i] = true;
            fence_delim = Some('~');
        }
    }

    struct RawBlock {
        start_line: usize,
        end_line: usize,
        question: ChoiceQuestion,
    }

    let mut blocks: Vec<RawBlock> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if in_fence[i] {
            i += 1;
            continue;
        }
        let Some(first_opt) = parse_option_line(lines[i]) else {
            i += 1;
            continue;
        };
        if first_opt.ordinal != 1 {
            i += 1;
            continue;
        }

        let style = first_opt.style;
        let opts_start = i;
        let mut options = vec![ChoiceOption {
            key: first_opt.key,
            text: first_opt.text,
            raw_label: None,
            description: None,
            recommended: first_opt.recommended,
        }];
        let mut expected_ord = 2usize;
        let mut last_opt_line = i;
        let mut j = i + 1;

        while j < lines.len() && !in_fence[j] {
            let line = lines[j];
            if line.trim().is_empty() {
                let mut k = j + 1;
                while k < lines.len() && lines[k].trim().is_empty() {
                    k += 1;
                }
                if k < lines.len()
                    && !in_fence[k]
                    && let Some(next_opt) = parse_option_line(lines[k])
                    && next_opt.style == style
                    && next_opt.ordinal == expected_ord
                {
                    j = k;
                    continue;
                }
                break;
            }

            if let Some(next_opt) = parse_option_line(line)
                && next_opt.style == style
                && next_opt.ordinal == expected_ord
            {
                if options.len() >= MAX_CHOICE_OPTIONS {
                    options.clear();
                    break;
                }
                options.push(ChoiceOption {
                    key: next_opt.key,
                    text: next_opt.text,
                    raw_label: None,
                    description: None,
                    recommended: next_opt.recommended,
                });
                expected_ord += 1;
                last_opt_line = j;
                j += 1;
                continue;
            }

            let is_indented = line.starts_with("  ") || line.starts_with('\t');
            if is_indented && parse_option_line(line).is_none() {
                if let Some(last) = options.last_mut() {
                    let cont = line.trim();
                    if !cont.is_empty() {
                        last.text.push(' ');
                        last.text.push_str(cont);
                        last_opt_line = j;
                    }
                }
                j += 1;
                continue;
            }

            break;
        }

        if options.len() >= 2 {
            let min_line = blocks.last().map_or(0, |b| b.end_line + 1);
            let mut prompt_line = None;
            let mut p = opts_start;
            while p > min_line {
                p -= 1;
                if in_fence[p] {
                    break;
                }
                if !lines[p].trim().is_empty() {
                    let candidate = lines[p].trim();
                    if !candidate.starts_with('|')
                        && !candidate.chars().all(|c| matches!(c, '-' | '*' | '_' | ' '))
                    {
                        prompt_line = Some(p);
                    }
                    break;
                }
            }

            let prompt = prompt_line
                .map(|idx| clean_question_prompt(lines[idx]))
                .unwrap_or_default();
            let all_options_are_questions =
                options.iter().all(|o| option_looks_like_question(&o.text));
            if !all_options_are_questions {
                let block_start = prompt_line.unwrap_or(opts_start);
                let multi_select = prompt_is_multi_select(&prompt);
                blocks.push(RawBlock {
                    start_line: block_start,
                    end_line: last_opt_line,
                    question: ChoiceQuestion {
                        id: None,
                        header: None,
                        prompt,
                        options,
                        multi_select,
                    },
                });
                i = last_opt_line + 1;
                continue;
            }
        }

        i = j.max(i + 1);
    }

    if blocks.is_empty() {
        return None;
    }

    let mut run_start = blocks.len() - 1;
    while run_start > 0 {
        let prev_end = blocks[run_start - 1].end_line;
        let curr_start = blocks[run_start].start_line;
        let gap_has_prose = (prev_end + 1..curr_start).any(|idx| !lines[idx].trim().is_empty());
        if gap_has_prose {
            break;
        }
        run_start -= 1;
    }
    let selected_blocks = &blocks[run_start..];
    let first_line = selected_blocks.first()?.start_line;
    let last_line = selected_blocks.last()?.end_line;

    let prefix_markdown = lines[..first_line].join("\n").trim().to_string();
    let suffix_markdown = lines[last_line + 1..].join("\n").trim().to_string();
    let questions = selected_blocks.iter().map(|b| b.question.clone()).collect();

    Some(ChoiceCardData {
        prefix_markdown,
        suffix_markdown,
        questions,
    })
}

/// Build a [`ChoiceCardData`] from native protocol [`QuestionItem`]s
/// (Claude `AskUserQuestion`, Codex `item/tool/requestUserInput`, etc.).
pub fn choice_card_from_questions(items: &[QuestionItem]) -> ChoiceCardData {
    let questions = items
        .iter()
        .map(|q| {
            let options = q
                .options
                .iter()
                .enumerate()
                .map(|(ix, opt)| {
                    let (clean_text, rec_in_label) = strip_recommended_marker(&opt.label);
                    let display = if clean_text.is_empty() {
                        opt.label.trim().to_string()
                    } else {
                        clean_text
                    };
                    ChoiceOption {
                        key: (ix + 1).to_string(),
                        text: display,
                        raw_label: Some(opt.label.clone()),
                        description: opt.description.clone(),
                        recommended: opt.recommended || rec_in_label,
                    }
                })
                .collect();
            ChoiceQuestion {
                id: (!q.id.is_empty()).then(|| q.id.clone()),
                header: q.header.clone(),
                prompt: q.prompt.clone(),
                options,
                multi_select: q.multi_select,
            }
        })
        .collect();
    ChoiceCardData {
        prefix_markdown: String::new(),
        suffix_markdown: String::new(),
        questions,
    }
}

/// Convert the user's [`ChoiceAnswer`]s on a native [`ChoiceCardData`] into the
/// `{ question_key -> Vec<String> }` map expected by `agl`'s `session.answer`.
pub fn question_answers_to_map(
    card: &ChoiceCardData,
    answers: &[ChoiceAnswer],
) -> Option<HashMap<String, Vec<String>>> {
    if card.questions.is_empty() || answers.len() < card.questions.len() {
        return None;
    }
    let mut out = HashMap::with_capacity(card.questions.len());
    for (q, ans) in card.questions.iter().zip(answers.iter()) {
        let mut vals: Vec<String> = ans
            .selected
            .iter()
            .filter_map(|&opt_ix| q.options.get(opt_ix))
            .map(|opt| opt.raw_label.clone().unwrap_or_else(|| opt.text.clone()))
            .collect();
        let custom = ans.custom.trim();
        if !custom.is_empty() {
            vals.push(custom.to_string());
        }
        if vals.is_empty() {
            return None;
        }
        let key = q.id.clone().unwrap_or_else(|| q.prompt.clone());
        out.insert(key, vals);
    }
    Some(out)
}

/// Reconstruct [`ChoiceAnswer`]s for a previously resolved native `ChatItem::Question`.
pub fn choice_answers_from_question_map(
    card: &ChoiceCardData,
    map: &HashMap<String, Vec<String>>,
) -> Vec<ChoiceAnswer> {
    card.questions
        .iter()
        .map(|q| {
            let key = q.id.as_deref().unwrap_or(q.prompt.as_str());
            let Some(vals) = map.get(key).or_else(|| map.get(q.prompt.as_str())) else {
                return ChoiceAnswer::default();
            };
            let mut selected = Vec::new();
            let mut custom_parts = Vec::new();
            for val in vals {
                let matched = q.options.iter().position(|opt| {
                    opt.raw_label.as_deref() == Some(val.as_str()) || opt.text == *val
                });
                if let Some(ix) = matched {
                    if !selected.contains(&ix) {
                        selected.push(ix);
                    }
                } else if !val.trim().is_empty() {
                    custom_parts.push(val.trim().to_string());
                }
            }
            ChoiceAnswer {
                selected,
                custom: custom_parts.join(", "),
            }
        })
        .collect()
}

/// Format the user's selections on a [`ChoiceCardData`] into a clear, readable
/// reply message that both humans and coding agents parse unambiguously.
pub fn format_choice_answer(card: &ChoiceCardData, answers: &[ChoiceAnswer]) -> Option<String> {
    if card.questions.is_empty() || answers.len() < card.questions.len() {
        return None;
    }
    let mut lines = Vec::with_capacity(card.questions.len());
    for (q_ix, (q, ans)) in card.questions.iter().zip(answers.iter()).enumerate() {
        let mut parts: Vec<String> = ans
            .selected
            .iter()
            .filter_map(|&opt_ix| q.options.get(opt_ix))
            .map(|opt| format!("[{}] {}", opt.key, opt.text))
            .collect();
        let custom = ans.custom.trim();
        if !custom.is_empty() {
            parts.push(custom.to_string());
        }
        if parts.is_empty() {
            return None;
        }
        let body = parts.join("；");
        if card.questions.len() == 1 {
            lines.push(body);
        } else {
            lines.push(format!("{}. {}", q_ix + 1, body));
        }
    }
    Some(lines.join("\n"))
}

fn find_option_by_token(q: &ChoiceQuestion, token: &str) -> Option<usize> {
    let cleaned = token
        .trim()
        .trim_matches(|c: char| matches!(c, '[' | ']' | '(' | ')' | '.' | '、' | ':' | '：' | ' '));
    if cleaned.is_empty() {
        return None;
    }
    q.options
        .iter()
        .position(|opt| opt.key.eq_ignore_ascii_case(cleaned))
}

/// Best-effort match of a subsequent user reply (such as `"3, 1"` or our
/// formatted `"1. [3] ...\n2. [1] ..."`) back to the selected options on a
/// historical [`ChoiceCardData`], so completed turns show what was chosen.
pub fn match_answered_choices(card: &ChoiceCardData, reply: &str) -> Option<Vec<ChoiceAnswer>> {
    let trimmed = reply.trim();
    if trimmed.is_empty() || card.questions.is_empty() {
        return None;
    }

    if card.questions.len() > 1 {
        let non_empty: Vec<&str> = trimmed
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        if non_empty.len() == card.questions.len() {
            let mut matched = Vec::with_capacity(card.questions.len());
            let mut ok = true;
            for (q_ix, (q, line)) in card.questions.iter().zip(non_empty.iter()).enumerate() {
                let prefix_dot = format!("{}.", q_ix + 1);
                let prefix_paren = format!("{})", q_ix + 1);
                let rest = line
                    .strip_prefix(&prefix_dot)
                    .or_else(|| line.strip_prefix(&prefix_paren))
                    .unwrap_or(line)
                    .trim();
                let mut selected = Vec::new();
                for part in rest.split(['；', ';']) {
                    let part = part.trim();
                    if let Some(after) = part.strip_prefix('[')
                        && let Some(close) = after.find(']')
                        && let Some(opt_ix) = find_option_by_token(q, &after[..close])
                    {
                        if !selected.contains(&opt_ix) {
                            selected.push(opt_ix);
                        }
                    } else if let Some(opt_ix) = find_option_by_token(q, part)
                        && !selected.contains(&opt_ix)
                    {
                        selected.push(opt_ix);
                    }
                }
                if selected.is_empty() {
                    ok = false;
                    break;
                }
                matched.push(ChoiceAnswer {
                    selected,
                    custom: String::new(),
                });
            }
            if ok {
                return Some(matched);
            }
        }
    }

    let tokens: Vec<&str> = trimmed
        .split(|c: char| matches!(c, ',' | '，' | '、' | ';' | '；' | '/' | '\n') || c.is_whitespace())
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.len() == card.questions.len() {
        let mut matched = Vec::with_capacity(card.questions.len());
        let mut ok = true;
        for (q, tok) in card.questions.iter().zip(tokens.iter()) {
            if let Some(opt_ix) = find_option_by_token(q, tok) {
                matched.push(ChoiceAnswer {
                    selected: vec![opt_ix],
                    custom: String::new(),
                });
            } else {
                ok = false;
                break;
            }
        }
        if ok {
            return Some(matched);
        }
    }

    if card.questions.len() == 1 {
        let q = &card.questions[0];
        let mut selected = Vec::new();
        for part in trimmed.split(['；', ';', ',', '，']) {
            let part = part.trim();
            if let Some(after) = part.strip_prefix('[')
                && let Some(close) = after.find(']')
                && let Some(opt_ix) = find_option_by_token(q, &after[..close])
            {
                if !selected.contains(&opt_ix) {
                    selected.push(opt_ix);
                }
            } else if let Some(opt_ix) = find_option_by_token(q, part)
                && !selected.contains(&opt_ix)
            {
                selected.push(opt_ix);
            }
        }
        if !selected.is_empty() {
            return Some(vec![ChoiceAnswer {
                selected,
                custom: String::new(),
            }]);
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_multi_question_bracketed_choice_card_like_antigravity() {
        let text = "\
希望把新功能放在哪个入口?
- [1] (Recommended) 在「新建智能体」里新增第 3 种方式
- [2] 在「设置」侧边栏新增独立页
- [3] 放在「本地电脑 → 智能体」里
- [4] 放在「本地电脑 → 联系人」里
回调链路希望怎么走?
- [1] (Recommended) 服务端直接收发
- [2] 走本地电脑转发";

        let card = extract_choice_card_from_text(text).expect("should parse multi-question card");
        assert!(card.prefix_markdown.is_empty());
        assert!(card.suffix_markdown.is_empty());
        assert_eq!(card.questions.len(), 2);

        assert_eq!(card.questions[0].prompt, "希望把新功能放在哪个入口?");
        assert_eq!(card.questions[0].options.len(), 4);
        assert!(card.questions[0].options[0].recommended);
        assert_eq!(card.questions[0].options[0].key, "1");
        assert_eq!(card.questions[0].options[0].text, "在「新建智能体」里新增第 3 种方式");
        assert!(!card.questions[0].options[2].recommended);

        assert_eq!(card.questions[1].prompt, "回调链路希望怎么走?");
        assert_eq!(card.questions[1].options.len(), 2);
        assert!(card.questions[1].options[0].recommended);

        let answers = vec![
            ChoiceAnswer { selected: vec![2], custom: String::new() },
            ChoiceAnswer { selected: vec![0], custom: String::new() },
        ];
        let formatted = format_choice_answer(&card, &answers).unwrap();
        assert_eq!(
            formatted,
            "1. [3] 放在「本地电脑 → 智能体」里\n2. [1] 服务端直接收发"
        );
        assert_eq!(match_answered_choices(&card, &formatted), Some(answers.clone()));
        assert_eq!(match_answered_choices(&card, "3, 1"), Some(answers.clone()));
        assert_eq!(match_answered_choices(&card, "3，1"), Some(answers));
    }

    #[test]
    fn extracts_choice_card_with_prefix_suffix_and_multi_select() {
        let text = "\
开始前先确认一下需求：

你需要启用哪些组件？（可多选）
- [1] (推荐) 选择卡片
- [2] 密钥输入框
- [3] 横向滑动卡片

选完我立刻开始实现。";
        let card = extract_choice_card_from_text(text).expect("should parse");
        assert_eq!(card.prefix_markdown, "开始前先确认一下需求：");
        assert_eq!(card.suffix_markdown, "选完我立刻开始实现。");
        assert_eq!(card.questions.len(), 1);
        assert!(card.questions[0].multi_select);
        assert!(card.questions[0].options[0].recommended);
        assert_eq!(card.questions[0].options[0].text, "选择卡片");

        let ans = vec![ChoiceAnswer { selected: vec![0, 2], custom: "加个快捷键".into() }];
        let formatted = format_choice_answer(&card, &ans).unwrap();
        assert_eq!(formatted, "[1] 选择卡片；[3] 横向滑动卡片；加个快捷键");
    }

    #[test]
    fn ignores_regular_numbered_lists_and_code_blocks() {
        let summary = "\
我已经完成了以下改动：
1. 修复了渲染问题
2. 添加了单元测试
3. 更新了文档";
        assert!(extract_choice_card_from_text(summary).is_none());

        let plain_numbered_question = "\
你需要启用哪些组件？
1. (推荐) 选择卡片
2. 密钥输入框";
        assert!(extract_choice_card_from_text(plain_numbered_question).is_none());

        let fenced = "\
示例格式如下：
```markdown
你选哪一个？
- [1] 选项一
- [2] 选项二
```";
        assert!(extract_choice_card_from_text(fenced).is_none());

        let links = "\
参考链接：
- [1](https://example.com/1)
- [2](https://example.com/2)";
        assert!(extract_choice_card_from_text(links).is_none());

        let followup_questions = "\
你想把**这两件事**按什么顺序/方案推进?
1. **自动归档**(前面那版方案): 默认是 **7 天** 还是 **默认关闭**?
2. **缓存过期提示改造**: 直接**删掉大黄框,改成 T3 Code 风格的输入框 `Compact` 小芯片**(一期先做 `onReturn`, 或者顺带把后台 `beforeCacheExpires` 也做了)?";
        assert!(extract_choice_card_from_text(followup_questions).is_none());

        let clarification_questions = "\
开始前我想确认两个问题：
1. 数据库选 PostgreSQL 还是 SQLite？
2. 是否需要支持多租户？";
        assert!(extract_choice_card_from_text(clarification_questions).is_none());
    }

    #[test]
    fn native_question_items_round_trip_answers() {
        let items = vec![QuestionItem {
            id: "db".into(),
            header: Some("Database".into()),
            prompt: "Which database?".into(),
            options: vec![
                agl::protocol::QuestionOption {
                    label: "PostgreSQL (Recommended)".into(),
                    description: Some("Best for production".into()),
                    recommended: true,
                },
                agl::protocol::QuestionOption {
                    label: "SQLite".into(),
                    description: None,
                    recommended: false,
                },
            ],
            multi_select: false,
        }];
        let card = choice_card_from_questions(&items);
        assert_eq!(card.questions.len(), 1);
        assert_eq!(card.questions[0].header.as_deref(), Some("Database"));
        assert_eq!(card.questions[0].options[0].text, "PostgreSQL");
        assert_eq!(
            card.questions[0].options[0].raw_label.as_deref(),
            Some("PostgreSQL (Recommended)")
        );
        assert!(card.questions[0].options[0].recommended);

        let picked = vec![ChoiceAnswer { selected: vec![0], custom: String::new() }];
        let map = question_answers_to_map(&card, &picked).expect("map");
        assert_eq!(map.get("db").unwrap(), &vec!["PostgreSQL (Recommended)".to_string()]);
        assert_eq!(choice_answers_from_question_map(&card, &map), picked);
    }
}
