//! SPDX license expression parsing.
//!
//! Expressions are parsed into alternative sets of required terms:
//! `MIT OR Apache-2.0` yields two alternatives, `MIT AND Apache-2.0` yields
//! one alternative containing both terms, and `Apache-2.0 WITH LLVM-exception`
//! yields one alternative containing both the license and the exception.

use std::collections::BTreeSet;

/// Parse an SPDX license expression into alternative sets of required terms.
pub fn license_alternatives(
    expression: &str,
) -> std::result::Result<Vec<BTreeSet<String>>, String> {
    let tokens = tokenize(expression)?;
    let mut parser = Parser {
        tokens,
        position: 0,
    };
    let alternatives = parser.parse_or()?;
    if parser.position != parser.tokens.len() {
        return Err(format!(
            "unexpected token `{}`",
            parser.tokens[parser.position].display()
        ));
    }
    if alternatives.is_empty() {
        return Err("empty expression".to_owned());
    }
    Ok(alternatives)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Identifier(String),
    And,
    Or,
    With,
    Open,
    Close,
}

impl Token {
    fn display(&self) -> String {
        match self {
            Self::Identifier(value) => value.clone(),
            Self::And => "AND".to_owned(),
            Self::Or => "OR".to_owned(),
            Self::With => "WITH".to_owned(),
            Self::Open => "(".to_owned(),
            Self::Close => ")".to_owned(),
        }
    }
}

fn tokenize(expression: &str) -> std::result::Result<Vec<Token>, String> {
    let mut tokens = Vec::new();
    let mut chars = expression.char_indices().peekable();
    while let Some((_, character)) = chars.peek().copied() {
        if character.is_whitespace() {
            chars.next();
            continue;
        }
        match character {
            '(' => {
                chars.next();
                tokens.push(Token::Open);
            }
            ')' => {
                chars.next();
                tokens.push(Token::Close);
            }
            // Cargo accepts the deprecated `/` separator in license metadata
            // (for example `MIT/Apache-2.0`) as a synonym for `OR`.
            '/' => {
                chars.next();
                tokens.push(Token::Or);
            }
            _ if is_identifier_char(character) => {
                let start = chars.peek().map(|(index, _)| *index).unwrap_or(0);
                let mut end = start;
                while let Some((index, character)) = chars.peek().copied() {
                    if !is_identifier_char(character) {
                        break;
                    }
                    end = index + character.len_utf8();
                    chars.next();
                }
                let identifier = &expression[start..end];
                tokens.push(match identifier.to_ascii_uppercase().as_str() {
                    "AND" => Token::And,
                    "OR" => Token::Or,
                    "WITH" => Token::With,
                    _ => Token::Identifier(identifier.to_owned()),
                });
            }
            _ => return Err(format!("invalid character `{character}`")),
        }
    }
    Ok(tokens)
}

fn is_identifier_char(character: char) -> bool {
    character.is_ascii_alphanumeric() || matches!(character, '.' | '-' | '+' | '_' | ':')
}

struct Parser {
    tokens: Vec<Token>,
    position: usize,
}

impl Parser {
    fn parse_or(&mut self) -> std::result::Result<Vec<BTreeSet<String>>, String> {
        let mut alternatives = self.parse_and()?;
        while self.peek() == Some(&Token::Or) {
            self.position += 1;
            alternatives.extend(self.parse_and()?);
        }
        Ok(deduplicate(alternatives))
    }

    fn parse_and(&mut self) -> std::result::Result<Vec<BTreeSet<String>>, String> {
        let mut alternatives = self.parse_factor()?;
        while self.peek() == Some(&Token::And) {
            self.position += 1;
            let right = self.parse_factor()?;
            alternatives = combine_and(alternatives, right);
        }
        Ok(alternatives)
    }

    fn parse_factor(&mut self) -> std::result::Result<Vec<BTreeSet<String>>, String> {
        let mut alternatives = match self.next() {
            Some(Token::Open) => {
                let alternatives = self.parse_or()?;
                match self.next() {
                    Some(Token::Close) => alternatives,
                    _ => return Err("missing closing parenthesis".to_owned()),
                }
            }
            Some(Token::Identifier(identifier)) => {
                vec![BTreeSet::from([identifier])]
            }
            Some(token) => return Err(format!("unexpected token `{}`", token.display())),
            None => return Err("unexpected end of expression".to_owned()),
        };

        if self.peek() == Some(&Token::With) {
            self.position += 1;
            let exception = match self.next() {
                Some(Token::Identifier(identifier)) => identifier,
                Some(token) => {
                    return Err(format!("unexpected token `{}` after WITH", token.display()))
                }
                None => return Err("missing exception after WITH".to_owned()),
            };
            for alternative in &mut alternatives {
                alternative.insert(exception.clone());
            }
        }
        Ok(alternatives)
    }

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.position)
    }

    fn next(&mut self) -> Option<Token> {
        let token = self.tokens.get(self.position).cloned();
        if token.is_some() {
            self.position += 1;
        }
        token
    }
}

fn combine_and(left: Vec<BTreeSet<String>>, right: Vec<BTreeSet<String>>) -> Vec<BTreeSet<String>> {
    let mut combined = Vec::new();
    for left_alternative in &left {
        for right_alternative in &right {
            let mut alternative = left_alternative.clone();
            alternative.extend(right_alternative.iter().cloned());
            combined.push(alternative);
        }
    }
    deduplicate(combined)
}

fn deduplicate(alternatives: Vec<BTreeSet<String>>) -> Vec<BTreeSet<String>> {
    let mut seen = BTreeSet::new();
    alternatives
        .into_iter()
        .filter(|alternative| seen.insert(alternative.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_or_expressions() {
        let alternatives = license_alternatives("MIT OR Apache-2.0").expect("parse");
        assert_eq!(alternatives.len(), 2);
        assert!(alternatives.contains(&BTreeSet::from(["MIT".to_owned()])));
    }

    #[test]
    fn parses_and_with_parentheses() {
        let alternatives =
            license_alternatives("(MIT AND Apache-2.0) OR BSD-3-Clause").expect("parse");
        assert_eq!(alternatives.len(), 2);
        assert!(alternatives.contains(&BTreeSet::from(["MIT".to_owned(), "Apache-2.0".to_owned()])));
    }

    #[test]
    fn parses_with_exception() {
        let alternatives = license_alternatives("Apache-2.0 WITH LLVM-exception").expect("parse");
        assert_eq!(
            alternatives[0],
            BTreeSet::from(["Apache-2.0".to_owned(), "LLVM-exception".to_owned()])
        );
    }

    #[test]
    fn parses_cargo_slash_separator_as_or() {
        for expression in ["MIT/Apache-2.0", "MIT / Apache-2.0", "Apache-2.0/MIT"] {
            let alternatives = license_alternatives(expression).expect("parse");
            assert_eq!(alternatives.len(), 2, "{expression}");
        }
        let alternatives = license_alternatives("MIT/Apache-2.0/MPL-2.0").expect("parse");
        assert_eq!(alternatives.len(), 3);
    }

    #[test]
    fn rejects_malformed_expressions() {
        assert!(license_alternatives("MIT AND").is_err());
        assert!(license_alternatives("(MIT").is_err());
        assert!(license_alternatives("MIT /").is_err());
        assert!(license_alternatives("/ MIT").is_err());
    }
}
