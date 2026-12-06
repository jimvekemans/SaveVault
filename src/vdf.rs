//! Steam's text KeyValues format (`.vdf`, `.acf`): `"key" "value"` pairs and `"key" { ... }`
//! blocks. Tolerant: whatever parses before a mistake is kept, nothing panics.

/// Deeper nesting than this is cut off, so a hostile file cannot exhaust the stack.
const MAX_DEPTH: usize = 32;

/// One `{ ... }` block (or the whole file): its entries in file order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VdfBlock {
    pub entries: Vec<(String, VdfValue)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VdfValue {
    Text(String),
    Block(VdfBlock),
}

impl VdfBlock {
    /// The text value of `key` in this block (keys compare without case, as Steam does).
    pub fn text(&self, key: &str) -> Option<&str> {
        self.entries.iter().find_map(|(k, v)| match v {
            VdfValue::Text(text) if k.eq_ignore_ascii_case(key) => Some(text.as_str()),
            _ => None,
        })
    }

    pub fn block(&self, key: &str) -> Option<&VdfBlock> {
        self.entries.iter().find_map(|(k, v)| match v {
            VdfValue::Block(block) if k.eq_ignore_ascii_case(key) => Some(block),
            _ => None,
        })
    }

    /// The nested blocks with their keys, in file order.
    pub fn blocks(&self) -> impl Iterator<Item = (&str, &VdfBlock)> {
        self.entries.iter().filter_map(|(k, v)| match v {
            VdfValue::Block(block) => Some((k.as_str(), block)),
            VdfValue::Text(_) => None,
        })
    }

    /// Every text value of `key`, at any depth, in file order.
    pub fn gather_texts(&self, key: &str) -> Vec<&str> {
        let mut found = Vec::new();
        for (k, v) in &self.entries {
            match v {
                VdfValue::Text(text) if k.eq_ignore_ascii_case(key) => {
                    found.push(text.as_str())
                }
                VdfValue::Text(_) => {}
                VdfValue::Block(block) => found.extend(block.gather_texts(key)),
            }
        }
        found
    }
}

pub fn parse_vdf(raw: &str) -> VdfBlock {
    let tokens = tokenize(raw);
    let mut position = 0;
    parse_block(&tokens, &mut position, 0)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Word(String),
    Open,
    Close,
}

/// Reads entries until the matching `}` (or the end of the file).
fn parse_block(tokens: &[Token], position: &mut usize, depth: usize) -> VdfBlock {
    let mut block = VdfBlock::default();
    while let Some(token) = tokens.get(*position) {
        *position += 1;
        let Token::Word(key) = token else {
            if *token == Token::Close {
                return block;
            }
            continue;
        };
        match tokens.get(*position) {
            Some(Token::Word(value)) => {
                *position += 1;
                block
                    .entries
                    .push((key.clone(), VdfValue::Text(value.clone())));
            }
            Some(Token::Open) => {
                *position += 1;
                if depth < MAX_DEPTH {
                    let nested = parse_block(tokens, position, depth + 1);
                    block.entries.push((key.clone(), VdfValue::Block(nested)));
                } else {
                    skip_block(tokens, position);
                }
            }
            Some(Token::Close) | None => {}
        }
    }
    block
}

/// Moves past a block that is nested too deeply, without recursing into it.
fn skip_block(tokens: &[Token], position: &mut usize) {
    let mut open_blocks = 1usize;
    while let Some(token) = tokens.get(*position) {
        *position += 1;
        match token {
            Token::Open => open_blocks += 1,
            Token::Close => {
                open_blocks -= 1;
                if open_blocks == 0 {
                    return;
                }
            }
            Token::Word(_) => {}
        }
    }
}

fn tokenize(raw: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => {}
            '/' if chars.peek() == Some(&'/') => {
                chars
                    .by_ref()
                    .take_while(|&next| next != '\n')
                    .for_each(drop);
            }
            '{' => tokens.push(Token::Open),
            '}' => tokens.push(Token::Close),
            '"' => tokens.push(Token::Word(read_quoted(&mut chars))),
            first => tokens.push(Token::Word(read_bare(first, &mut chars))),
        }
    }
    tokens
}

/// A quoted word after its opening `"`; `\n`, `\t`, `\\` and `\"` are unescaped.
fn read_quoted(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> String {
    let mut word = String::new();
    while let Some(c) = chars.next() {
        match c {
            '"' => break,
            '\\' => match chars.next() {
                Some('n') => word.push('\n'),
                Some('t') => word.push('\t'),
                Some(other) => word.push(other),
                None => break,
            },
            other => word.push(other),
        }
    }
    word
}

/// An unquoted word: everything up to whitespace, a brace or a quote.
fn read_bare(
    first: char,
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
) -> String {
    let mut word = String::from(first);
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() || matches!(c, '{' | '}' | '"') {
            break;
        }
        word.push(c);
        chars.next();
    }
    word
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_blocks_and_escapes_are_read() {
        let raw = r#"
// a comment
"users"
{
	"76561197960265839"
	{
		"AccountName"		"alice"
		"PersonaName"		"Charlie \"C\""
	}
}
"#;
        let root = parse_vdf(raw);
        let users = root.block("USERS").unwrap();
        let (key, alice) = users.blocks().next().unwrap();
        assert_eq!(key, "76561197960265839");
        assert_eq!(alice.text("accountname"), Some("alice"));
        assert_eq!(alice.text("PersonaName"), Some("Charlie \"C\""));
    }

    #[test]
    fn windows_paths_keep_single_backslashes() {
        let root = parse_vdf(
            r#""libraryfolders" { "0" { "path" "C:\\Program Files (x86)\\Steam" } }"#,
        );
        assert_eq!(
            root.gather_texts("path"),
            vec![r"C:\Program Files (x86)\Steam"]
        );
    }

    #[test]
    fn broken_input_keeps_what_parsed_and_never_panics() {
        let root = parse_vdf(r#""a" "1" "b" { "c" "2" "unterminated"#);
        assert_eq!(root.text("a"), Some("1"));
        assert_eq!(root.block("b").unwrap().text("c"), Some("2"));
        assert_eq!(parse_vdf("}}}{{{").entries.len(), 0);
        assert_eq!(parse_vdf("").entries.len(), 0);
    }

    #[test]
    fn very_deep_nesting_is_cut_off() {
        let raw = format!(
            "{}\"leaf\" \"x\"{}",
            "\"k\" {".repeat(10_000),
            "}".repeat(10_000)
        );
        let root = parse_vdf(&raw);
        assert!(
            root.gather_texts("leaf").is_empty(),
            "nesting beyond the limit is skipped"
        );
        let shallow = format!("{}\"leaf\" \"x\"{}", "\"k\" {".repeat(5), "}".repeat(5));
        assert_eq!(parse_vdf(&shallow).gather_texts("leaf"), vec!["x"]);
    }
}
