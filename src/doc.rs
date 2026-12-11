use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range as ByteRange;

use lsp_types::{
    CompletionItem, CompletionItemKind, CompletionResponse, Diagnostic, DiagnosticSeverity,
    DocumentSymbol, GotoDefinitionResponse, Hover, HoverContents, Location, MarkupContent,
    MarkupKind, Position, Range, SymbolKind, TextEdit, Url,
};
use oxrdf::vocab::rdfs;
use oxrdf::{NamedNodeRef, NamedOrBlankNode, Term};
use oxttl::TurtleParser;
use turtle_index::{Stmt, SubjectTerm, TurtleIndex};

use crate::scan::{Ctx, Token, ctx, is_name_char, name_start, token_at};

/// Base for relative IRIs when the file declares no `@base` (they are valid Turtle; only the
/// parser needs *some* base to accept them). An `@base` in the file overrides it.
const FALLBACK_BASE: &str = "http://turtle-lsp.invalid/";

/// Prefixes offered by completion even when nothing in the project declares them.
// Deliberately not rowl's STANDARD_PREFIXES: wasm (no rowl), `dcterms`, order drives completion.
const WELL_KNOWN: &[(&str, &str)] = &[
    ("rdf", "http://www.w3.org/1999/02/22-rdf-syntax-ns#"),
    ("rdfs", "http://www.w3.org/2000/01/rdf-schema#"),
    ("owl", "http://www.w3.org/2002/07/owl#"),
    ("xsd", "http://www.w3.org/2001/XMLSchema#"),
    ("skos", "http://www.w3.org/2004/02/skos/core#"),
    ("dcterms", "http://purl.org/dc/terms/"),
];

const SKOS_PREF_LABEL: NamedNodeRef<'static> = NamedNodeRef::new_unchecked("http://www.w3.org/2004/02/skos/core#prefLabel");
const SKOS_DEFINITION: NamedNodeRef<'static> = NamedNodeRef::new_unchecked("http://www.w3.org/2004/02/skos/core#definition");
const LABELS: &[NamedNodeRef<'static>] = &[rdfs::LABEL, SKOS_PREF_LABEL];
const COMMENTS: &[NamedNodeRef<'static>] = &[rdfs::COMMENT, SKOS_DEFINITION];

/// True when the URI path ends in `.ttl` / `.turtle` (case-insensitive).
pub fn is_turtle_uri(uri: &Url) -> bool {
    let p = uri.path().to_ascii_lowercase();
    p.ends_with(".ttl") || p.ends_with(".turtle")
}

/// One open Turtle document.
pub struct TurtleDoc {
    ix: TurtleIndex,
}

impl TurtleDoc {
    pub fn new(text: &str) -> Self {
        Self { ix: TurtleIndex::parse(text) }
    }

    pub fn index(&self) -> &TurtleIndex {
        &self.ix
    }

    // ---- positions -------------------------------------------------------------------

    fn range(&self, r: ByteRange<usize>) -> Range {
        let pos = |o| {
            let (line, col) = self.ix.line_col(o);
            Position::new(line as u32, col as u32)
        };
        Range::new(pos(r.start), pos(r.end))
    }

    /// `(cursor offset, line start offset, line text)` for an LSP position.
    fn line_at(&self, pos: Position) -> Option<(usize, usize, &str)> {
        let off = self.ix.offset_at(pos.line as usize, pos.character as usize)?;
        let start = self.ix.offset_at(pos.line as usize, 0)?;
        let end = self.ix.offset_at(pos.line as usize, usize::MAX)?;
        Some((off, start, self.ix.slice(start..end)))
    }

    /// Token under the cursor with its absolute start offset.
    fn token_under(&self, pos: Position) -> Option<(Token<'_>, usize)> {
        let (off, start, line) = self.line_at(pos)?;
        Some((token_at(self.ix.text(), start..start + line.len(), off - start)?, start))
    }

    /// The absolute IRI a token stands for; `Err(prefix)` when the prefix is not declared.
    fn resolve(&self, tok: &Token<'_>, line_start: usize) -> Option<Result<String, String>> {
        let at = line_start + tok.range().start;
        match tok {
            Token::Iri { text, .. } => Some(Ok(self.ix.resolve_at(text, at))),
            Token::PName { text, .. } => {
                if text.starts_with("_:") {
                    return None; // blank node label
                }
                // The `pfx:` being declared in `@prefix pfx: <iri>` is not "in force" at itself.
                if let Some(d) = self.ix.prefixes.iter().find(|d| d.span.contains(&at) && format!("{}:", d.name) == *text) {
                    return Some(Ok(d.iri.clone()));
                }
                Some(self.ix.expand_pname(text, at).ok_or_else(|| text.split(':').next().unwrap_or("").to_string()))
            }
        }
    }

    // ---- diagnostics ---------------------------------------------------------------------

    /// The first `oxttl` syntax error (if any) as one LSP diagnostic.
    /// ponytail: full re-parse on every call and first error only; upgrade: cap the input size /
    /// report one error per `turtle-index` statement.
    pub fn diagnostics(&self) -> Vec<Diagnostic> {
        let parser = TurtleParser::new()
            .with_base_iri(FALLBACK_BASE)
            .unwrap_or_else(|_| TurtleParser::new());
        let Some(err) = parser.for_slice(self.ix.text()).find_map(Result::err) else {
            return vec![];
        };
        let loc = err.location();
        let len = self.ix.text().len();
        let (mut s, mut e) = (loc.start.offset as usize, loc.end.offset as usize);
        if e <= s {
            // Zero-width (typically end of file): cover the next char, else the last non-blank one.
            e = self.ix.text()[s.min(len)..].chars().next().map_or(s, |c| s + c.len_utf8());
            if e == s {
                let t = self.ix.text().trim_end();
                s = t.char_indices().last().map_or(0, |(i, _)| i);
                e = t.len().max(s);
            }
        }
        vec![Diagnostic {
            range: self.range(s..e),
            severity: Some(DiagnosticSeverity::ERROR),
            source: Some("turtle".into()),
            message: err.message().to_string(),
            ..Default::default()
        }]
    }

    // ---- completion ----------------------------------------------------------------------

    /// Completion at `pos`. `extra` = `(prefix, namespace)` pairs declared elsewhere in the
    /// project (other open turtle files); offered together with the well-known vocabularies,
    /// and picking an undeclared one also inserts its `@prefix` line at the top of the file.
    pub fn completion(&self, pos: Position, extra: &[(String, String)]) -> Option<CompletionResponse> {
        let (off, start, line) = self.line_at(pos)?;
        let col = off - start;
        if ctx(self.ix.slice(0..off)) != Ctx::Code {
            return None;
        }
        let word = &line[name_start(line, col)..col];
        let declared = self.ix.prefixes_at(off);
        let mut items = Vec::new();

        if let Some((p, _)) = word.split_once(':') {
            // `pfx:Lo` -> local names of subjects defined in this file under that namespace.
            let Some(&(_, ns)) = declared.iter().find(|(n, _)| n == &p) else { return None };
            let mut seen = BTreeSet::new();
            for s in &self.ix.stmts {
                let SubjectTerm::Iri(iri) = &s.subject else { continue };
                let Some(local) = iri.strip_prefix(ns) else { continue };
                if local.is_empty() || !local.chars().all(|c| is_name_char(c) && c != ':') {
                    continue;
                }
                let label = format!("{p}:{local}");
                if label.starts_with(word) && seen.insert(label.clone()) {
                    items.push(item(label, CompletionItemKind::VALUE, Some(iri.clone()), None));
                }
            }
        } else {
            for (n, ns) in &declared {
                items.push(item(format!("{n}:"), CompletionItemKind::MODULE, Some((*ns).into()), None));
            }
            let extras = extra.iter().map(|(n, i)| (n.as_str(), i.as_str())).chain(WELL_KNOWN.iter().copied());
            let mut seen: BTreeSet<&str> = declared.iter().map(|(n, _)| *n).collect();
            for (n, ns) in extras {
                if seen.insert(n) {
                    let edit = TextEdit::new(
                        Range::new(Position::new(0, 0), Position::new(0, 0)),
                        format!("@prefix {n}: <{ns}> .\n"),
                    );
                    items.push(item(format!("{n}:"), CompletionItemKind::MODULE, Some(ns.into()), Some(vec![edit])));
                }
            }
            items.retain(|i| i.label.starts_with(word));
        }
        (!items.is_empty()).then_some(CompletionResponse::Array(items))
    }

    // ---- hover / definition ----------------------------------------------------------------

    pub fn hover(&self, pos: Position) -> Option<Hover> {
        let (tok, line_start) = self.token_under(pos)?;
        let range = self.range(line_start + tok.range().start..line_start + tok.range().end);
        let text = match self.resolve(&tok, line_start)? {
            Err(p) => format!("Undeclared prefix `{p}:`"),
            Ok(iri) => {
                let (labels, comments) = self.annotations(&iri);
                let mut s = format!("`<{iri}>`");
                // ponytail: first label/comment only, no language preference.
                if let Some(l) = labels.first() {
                    s.push_str(&format!("\n\n**{l}**"));
                }
                if let Some(c) = comments.first() {
                    s.push_str(&format!("\n\n{c}"));
                }
                s
            }
        };
        Some(Hover {
            contents: HoverContents::Markup(MarkupContent { kind: MarkupKind::Markdown, value: text }),
            range: Some(range),
        })
    }

    /// `rdfs:label`/`skos:prefLabel` and `rdfs:comment`/`skos:definition` literals of the
    /// statements whose subject is `iri`, obtained by re-parsing each statement with `oxttl`
    /// under the prefixes/base in force there.
    fn annotations(&self, iri: &str) -> (Vec<String>, Vec<String>) {
        let (mut labels, mut comments) = (vec![], vec![]);
        for s in self.ix.stmts.iter().filter(|s| s.subject == SubjectTerm::Iri(iri.into())) {
            let mut src = String::new();
            let mut seen = BTreeSet::new();
            for d in self.ix.prefixes.iter().rev().filter(|d| d.span.end <= s.span.start) {
                if seen.insert(&d.name) {
                    src.push_str(&format!("@prefix {}: <{}> .\n", d.name, d.iri));
                }
            }
            if let Some(b) = self.ix.base_decls.iter().rev().find(|b| b.span.end <= s.span.start) {
                src.insert_str(0, &format!("@base <{}> .\n", b.iri));
            }
            src.push_str(self.ix.stmt_text(s));
            for t in TurtleParser::new().with_base_iri(FALLBACK_BASE).into_iter().flat_map(|p| p.for_slice(&src)).flatten() {
                let (NamedOrBlankNode::NamedNode(sub), Term::Literal(lit)) = (&t.subject, &t.object) else { continue };
                if sub.as_str() != iri {
                    continue;
                }
                let p = t.predicate.as_ref();
                if LABELS.contains(&p) {
                    labels.push(lit.value().to_string());
                } else if COMMENTS.contains(&p) {
                    comments.push(lit.value().to_string());
                }
            }
        }
        (labels, comments)
    }

    /// Statement(s) of this file whose subject is the IRI under the cursor.
    pub fn definition(&self, uri: &Url, pos: Position) -> Option<GotoDefinitionResponse> {
        let (tok, line_start) = self.token_under(pos)?;
        let iri = self.resolve(&tok, line_start)?.ok()?;
        let locs: Vec<Location> = self
            .ix
            .stmts
            .iter()
            .filter(|s| s.subject == SubjectTerm::Iri(iri.clone()))
            .map(|s| Location::new(uri.clone(), self.range(s.span.clone())))
            .collect();
        (!locs.is_empty()).then_some(GotoDefinitionResponse::Array(locs))
    }

    // ---- symbols -----------------------------------------------------------------------------

    /// One symbol per statement (flat), named by the subject as written.
    #[allow(deprecated)] // DocumentSymbol::deprecated must be spelled out
    pub fn document_symbols(&self) -> Vec<DocumentSymbol> {
        self.ix
            .stmts
            .iter()
            .map(|s| DocumentSymbol {
                name: self.symbol_name(s),
                detail: None,
                kind: self.symbol_kind(s),
                tags: None,
                deprecated: None,
                range: self.range(s.span.clone()),
                selection_range: self.range(s.subject_span.clone()),
                children: None,
            })
            .collect()
    }

    fn symbol_name(&self, s: &Stmt) -> String {
        let n = self.ix.slice(s.subject_span.clone());
        if n.chars().any(|c| !c.is_whitespace()) { n.to_string() } else { "?".into() }
    }

    // ponytail: substring heuristic ("...Class" / "...Property" anywhere in the statement); upgrade:
    // look at the `a` object via oxttl like `annotations` does.
    fn symbol_kind(&self, s: &Stmt) -> SymbolKind {
        let t = self.ix.stmt_text(s);
        if t.contains("Class") {
            SymbolKind::CLASS
        } else if t.contains("Property") {
            SymbolKind::PROPERTY
        } else {
            SymbolKind::OBJECT
        }
    }
}

fn item(label: String, kind: CompletionItemKind, detail: Option<String>, edits: Option<Vec<TextEdit>>) -> CompletionItem {
    CompletionItem { label, kind: Some(kind), detail, additional_text_edits: edits, ..Default::default() }
}

/// The open Turtle documents of one LSP session.
#[derive(Default)]
pub struct TurtleDocs {
    docs: BTreeMap<Url, TurtleDoc>,
}

impl TurtleDocs {
    /// didOpen / full-text didChange (an unknown URI is simply opened).
    pub fn set(&mut self, uri: Url, text: &str) {
        self.docs.insert(uri, TurtleDoc::new(text));
    }

    pub fn remove(&mut self, uri: &Url) {
        self.docs.remove(uri);
    }

    pub fn get(&self, uri: &Url) -> Option<&TurtleDoc> {
        self.docs.get(uri)
    }

    /// `(prefix, namespace)` declared by the *other* open turtle documents (first wins per name).
    pub fn project_prefixes(&self, except: &Url) -> Vec<(String, String)> {
        let mut m: BTreeMap<&str, &str> = BTreeMap::new();
        for (_, d) in self.docs.iter().filter(|(u, _)| *u != except) {
            for p in &d.ix.prefixes {
                m.entry(&p.name).or_insert(&p.iri);
            }
        }
        m.into_iter().map(|(n, i)| (n.into(), i.into())).collect()
    }
}
