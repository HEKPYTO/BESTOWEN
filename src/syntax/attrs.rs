//! Attribute capture (roadmap 1.3).
//!
//! `@moduledoc`, `@doc`, `@behaviour` and `@type` are the four the semantic
//! layer needs on day one. This module only *reads what was written*: it
//! resolves nothing, which is the boundary that keeps `ModuleIndex`
//! recomputable from a single file.
//!
//! Retrieval is by line number as well as by name, because that is the shape
//! an editor asks in: "what is documented here?"

use rowan::{SyntaxNode, TextRange};

use crate::syntax::kind::Bestowen;
use crate::syntax::token::LineIndex;
// Imported narrowly: a glob would shadow `String` with the `String`
// token kind, which is a mistake this file has now made twice.
use crate::syntax::SyntaxKind::{At, Attribute as AttributeNode};

/// One attribute, with where it was written.
#[derive(Clone, Debug)]
pub struct Attribute {
    /// The name without the `@`: `doc`, `moduledoc`, `behaviour`, `type`.
    pub name: String,
    /// 1-based line the `@` sits on.
    pub line: u32,
    /// The attribute's text, including the `@`.
    pub text: String,
    /// The value's text with surrounding whitespace removed, if the attribute
    /// has one. Empty for a bare `@doc` with nothing after it.
    pub value: String,
    pub range: TextRange,
}

impl Attribute {
    /// True for the four the semantic layer treats specially.
    pub fn is_documentation(&self) -> bool {
        matches!(self.name.as_str(), "moduledoc" | "doc")
    }
}

/// Every attribute in the tree, in source order.
///
/// Walks the whole file rather than only module bodies, because a `@doc` can
/// legally sit inside a `def` and L3 must not have to guess where to look.
pub fn attributes(node: &SyntaxNode<Bestowen>, lines: &LineIndex, src: &str) -> Vec<Attribute> {
    let mut found = Vec::new();
    for attr in node.descendants().filter(|n| n.kind() == AttributeNode) {
        // The `@` is the first non-trivia token; the name is the next one.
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
        // Everything after the name is the value, minus the trailing trivia
        // that belongs to whatever follows the attribute.
        // The value is whatever follows the name, and it is usually a *node*
        // rather than a token: `@behaviour GenServer` parses `GenServer` as a
        // call. Collecting only tokens would silently drop it.
        let mut value = std::string::String::new();
        for child in attr.children_with_tokens().skip(2) {
            if child.kind().is_trivia() {
                if value.is_empty() {
                    continue; // the gap between the name and its value
                }
                break; // the gap that belongs to whatever follows
            }
            value.push_str(&child.to_string());
        }
        let value = value.trim().to_string();
        // The node's own range starts at the `@`, because the parser flushes
        // trivia before every node. Reading the line from the node start
        // rather than the `@` is what put a `@moduledoc` on line 1.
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

/// The attribute whose `@` is on `line`, if any.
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

/// The first attribute with the given name, e.g. `moduledoc`.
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

/// The `@moduledoc` of a module, as text.
///
/// A heredoc `@moduledoc` has its indentation stripped by Elixir before anyone
/// sees it. We do not reproduce that here: the semantic layer needs the
/// literal source range to build a hover, and a de-indenting pass would make
/// the range and the text disagree.
pub fn moduledoc(node: &SyntaxNode<Bestowen>, lines: &LineIndex, src: &str) -> Option<String> {
    attribute_named(node, lines, src, "moduledoc")
        .map(|a| a.value)
        .filter(|v| !v.is_empty())
}

/// The `@behaviour` names a module declares, in order.
pub fn behaviours(node: &SyntaxNode<Bestowen>, lines: &LineIndex, src: &str) -> Vec<String> {
    attributes(node, lines, src)
        .into_iter()
        .filter(|a| a.name == "behaviour")
        .map(|a| a.value)
        .filter(|v| !v.is_empty())
        .collect()
}

/// A convenience so callers do not have to build a `LineIndex` themselves.
///
/// Fine for one-shot use such as a CLI. Hot paths keep the index on the
/// database and pass it in, because rebuilding it per file would be O(n) each.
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
        // `@doc` is legal inside a module body between clauses. L3 must not
        // have to guess which attributes are "module-level".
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
        // `@doc` followed by a blank line is a real pattern; conflating it
        // with an absent attribute would lose information L3 needs.
        let src = "defmodule A do\n  @doc\n  def f, do: :ok\nend\n";
        let found = attrs(src);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "doc");
        assert!(found[0].value.is_empty());
    }
}
