use rowan::{SyntaxNode, TextRange};

use crate::syntax::kind::Bestowen;
use crate::syntax::token::LineIndex;
use crate::syntax::SyntaxKind::{At, Attribute as AttributeNode};

#[derive(Clone, Debug)]
pub struct Attribute {
    pub name: String,
    pub line: u32,
    pub text: String,
    pub value: String,
    pub range: TextRange,
}

impl Attribute {
    pub fn is_documentation(&self) -> bool {
        matches!(self.name.as_str(), "moduledoc" | "doc")
    }
}

pub fn attributes(node: &SyntaxNode<Bestowen>, lines: &LineIndex, src: &str) -> Vec<Attribute> {
    let mut found = Vec::new();
    for attr in node.descendants().filter(|n| n.kind() == AttributeNode) {
        let mut tokens = attr
            .children_with_tokens()
            .filter_map(|c| c.into_token())
            .filter(|t| !t.kind().is_trivia());
        let (Some(at), Some(name)) = (tokens.next(), tokens.next()) else {
            continue;
        };
        if at.kind() != At {
            continue;
        }
        let name = name.text().to_string();
        let mut value = std::string::String::new();
        for child in attr.children_with_tokens().skip(2) {
            if child.kind().is_trivia() {
                if value.is_empty() {
                    continue;
                }
                break;
            }
            value.push_str(&child.to_string());
        }
        let value = value.trim().to_string();
        let range = attr.text_range();
        let (line, _) = lines.line_col(src, u32::from(range.start()) as usize);
        found.push(Attribute {
            name,
            line,
            text: attr.to_string(),
            value,
            range,
        });
    }
    found
}

pub fn attribute_at_line(
    node: &SyntaxNode<Bestowen>,
    lines: &LineIndex,
    src: &str,
    line: u32,
) -> Option<Attribute> {
    attributes(node, lines, src)
        .into_iter()
        .find(|a| a.line == line)
}

pub fn attribute_named(
    node: &SyntaxNode<Bestowen>,
    lines: &LineIndex,
    src: &str,
    name: &str,
) -> Option<Attribute> {
    attributes(node, lines, src)
        .into_iter()
        .find(|a| a.name == name)
}

pub fn moduledoc(node: &SyntaxNode<Bestowen>, lines: &LineIndex, src: &str) -> Option<String> {
    attribute_named(node, lines, src, "moduledoc")
        .map(|a| a.value)
        .filter(|v| !v.is_empty())
}

pub fn behaviours(node: &SyntaxNode<Bestowen>, lines: &LineIndex, src: &str) -> Vec<String> {
    attributes(node, lines, src)
        .into_iter()
        .filter(|a| a.name == "behaviour")
        .map(|a| a.value)
        .filter(|v| !v.is_empty())
        .collect()
}

pub fn for_source(node: &SyntaxNode<Bestowen>, src: &str) -> Vec<Attribute> {
    attributes(node, &LineIndex::new(src), src)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::syntax::parse_str;

    fn attrs(src: &str) -> Vec<Attribute> {
        let parse = parse_str(src);
        for_source(&parse.syntax, src)
    }

    #[test]
    fn captures_the_four_module_attributes() {
        let src = "defmodule A do\n  @moduledoc \"\"\"\n  docs\n  \"\"\"\n  @behaviour GenServer\n  @type t :: %__MODULE__{}\n  def f, do: :ok\nend\n";
        let found = attrs(src);
        let names: Vec<&str> = found.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["moduledoc", "behaviour", "type"]);
        assert_eq!(found[0].line, 2);
        assert_eq!(found[1].line, 5);
        assert_eq!(found[2].line, 6);
        assert_eq!(found[1].value, "GenServer");
    }

    #[test]
    fn a_doc_inside_a_def_is_still_captured() {
        let src = "defmodule A do\n  def f, do: :ok\n\n  @doc \"about f\"\n  def g, do: :ok\nend\n";
        let found = attrs(src);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "doc");
        assert_eq!(found[0].value, "\"about f\"");
        assert_eq!(found[0].line, 4);
    }

    #[test]
    fn retrieval_by_line_and_by_name_agree() {
        let src = "defmodule A do\n  @moduledoc \"hi\"\n  @behaviour GenServer\nend\n";
        let parse = parse_str(src);
        let lines = LineIndex::new(src);
        let a = attribute_at_line(&parse.syntax, &lines, src, 3).expect("nothing on line 3");
        assert_eq!(a.name, "behaviour");
        let b = attribute_named(&parse.syntax, &lines, src, "behaviour").expect("no behaviour");
        assert_eq!(a.range, b.range);
        assert!(attribute_at_line(&parse.syntax, &lines, src, 99).is_none());
    }

    #[test]
    fn moduledoc_and_behaviours_are_readable_directly() {
        let src = "defmodule A do\n  @moduledoc \"the docs\"\n  @behaviour GenServer\n  @behaviour Supervisor\nend\n";
        let parse = parse_str(src);
        let lines = LineIndex::new(src);
        assert_eq!(
            moduledoc(&parse.syntax, &lines, src).as_deref(),
            Some("\"the docs\"")
        );
        assert_eq!(
            behaviours(&parse.syntax, &lines, src),
            ["GenServer", "Supervisor"]
        );
    }

    #[test]
    fn an_attribute_with_no_value_captures_as_empty_not_missing() {
        let src = "defmodule A do\n  @doc\n  def f, do: :ok\nend\n";
        let found = attrs(src);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "doc");
        assert!(found[0].value.is_empty());
    }
}
