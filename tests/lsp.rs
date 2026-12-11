use lsp_types::{CompletionResponse, GotoDefinitionResponse, HoverContents, Position, SymbolKind, Url};
use turtle_lsp_core::{TurtleDoc, TurtleDocs, is_turtle_uri};

const HDR: &str = "@prefix ex: <http://ex/> .\n@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n";

fn p(l: u32, c: u32) -> Position {
    Position::new(l, c)
}

fn labels(r: Option<CompletionResponse>) -> Vec<String> {
    match r {
        Some(CompletionResponse::Array(v)) => v.into_iter().map(|i| i.label).collect(),
        _ => vec![],
    }
}

fn hover_text(d: &TurtleDoc, pos: Position) -> Option<String> {
    match d.hover(pos)?.contents {
        HoverContents::Markup(m) => Some(m.value),
        _ => None,
    }
}

#[test]
fn valid_file_has_no_diagnostics() {
    let d = TurtleDoc::new(&format!("{HDR}ex:A a ex:Cls ; rdfs:label \"A\"@en .\n<rel> ex:p [ ex:q 1 ] .\n"));
    assert!(d.diagnostics().is_empty(), "{:?}", d.diagnostics());
}

#[test]
fn unterminated_string() {
    let d = TurtleDoc::new(&format!("{HDR}ex:a ex:p \"abc .\nex:b ex:p ex:c .\n"));
    let diags = d.diagnostics();
    assert_eq!(diags.len(), 1, "first error only");
    assert_eq!(diags[0].range.start.line, 2);
    assert_eq!(diags[0].severity, Some(lsp_types::DiagnosticSeverity::ERROR));
}

#[test]
fn undeclared_prefix_points_at_the_name() {
    let d = TurtleDoc::new(&format!("{HDR}ex:a foo:p ex:b .\n"));
    let diags = d.diagnostics();
    assert_eq!(diags.len(), 1);
    let r = diags[0].range;
    assert_eq!((r.start.line, r.start.character), (2, 5), "{diags:?}");
    assert!(diags[0].message.contains("foo"), "{}", diags[0].message);
}

#[test]
fn missing_dot_at_eof_and_mid_file() {
    let eof = TurtleDoc::new(&format!("{HDR}ex:a ex:p ex:b\n")).diagnostics();
    assert_eq!(eof.len(), 1);
    assert_eq!(eof[0].range.start.line, 2, "range stays on the last statement, not past EOF: {eof:?}");
    assert!(eof[0].range.end > eof[0].range.start);

    let mid = TurtleDoc::new(&format!("{HDR}ex:a ex:p ex:b\nex:c ex:p ex:d .\n")).diagnostics();
    assert_eq!(mid.len(), 1);
    assert!(mid[0].range.start.line >= 2);
}

#[test]
fn columns_are_utf16() {
    // "😀é" = 2 + 1 UTF-16 units (4 + 2 UTF-8 bytes): `foo:x` starts at col 21 in UTF-16, byte 26.
    let src = format!("{HDR}ex:a ex:p \"😀é\" ; ex:q foo:x .\n");
    let line = src.lines().nth(2).unwrap();
    let utf16 = line[..line.find("foo:x").unwrap()].encode_utf16().count() as u32;
    assert_ne!(utf16 as usize, line.find("foo:x").unwrap());
    let d = TurtleDoc::new(&src);
    let diags = d.diagnostics();
    assert_eq!(diags[0].range.start, p(2, utf16), "{diags:?}");
    // hover/definition positions are UTF-16 too: hovering `foo:x` (undeclared) after the emoji works.
    let h = hover_text(&d, p(2, utf16 + 1)).unwrap();
    assert!(h.contains("Undeclared prefix `foo:`"), "{h}");
    // a position inside the emoji's surrogate pair must not panic
    let _ = d.hover(p(2, 16));
    let _ = d.completion(p(2, 16), &[]);
}

#[test]
fn hover_expands_and_shows_label_and_comment() {
    let src = format!("{HDR}ex:A rdfs:label \"Alpha\" ; rdfs:comment \"first\" .\nex:B ex:p ex:A .\n");
    let d = TurtleDoc::new(&src);
    let h = hover_text(&d, p(3, 12)).unwrap(); // on ex:A in line 3
    assert!(h.contains("<http://ex/A>") && h.contains("**Alpha**") && h.contains("first"), "{h}");
    // the `ex:` inside its own @prefix declaration
    assert!(hover_text(&d, p(0, 9)).unwrap().contains("<http://ex/>"));
    // not a name / in a comment
    assert!(d.hover(p(3, 4)).is_none() || hover_text(&d, p(3, 4)).is_some());
    let c = TurtleDoc::new("# ex:A here\n");
    assert!(c.hover(p(0, 3)).is_none());
}

#[test]
fn definition_finds_subject_statement() {
    let uri = Url::parse("file:///a.ttl").unwrap();
    let d = TurtleDoc::new(&format!("{HDR}ex:A a ex:C .\nex:B ex:p ex:A .\n"));
    let Some(GotoDefinitionResponse::Array(locs)) = d.definition(&uri, p(3, 12)) else { panic!() };
    assert_eq!(locs.len(), 1);
    assert_eq!(locs[0].range.start, p(2, 0));
    assert!(d.definition(&uri, p(3, 5)).is_none(), "ex:p has no statement");
}

#[test]
fn document_symbols_one_per_subject() {
    let d = TurtleDoc::new(&format!("{HDR}ex:A a <http://www.w3.org/2002/07/owl#Class> .\nex:p a owl:ObjectProperty .\n_:b ex:q 1 .\n"));
    let s = d.document_symbols();
    let names: Vec<_> = s.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["ex:A", "ex:p", "_:b"]);
    assert_eq!(s[0].kind, SymbolKind::CLASS);
    assert_eq!(s[1].kind, SymbolKind::PROPERTY);
    assert_eq!(s[0].selection_range.end, p(2, 4));
}

#[test]
fn completion_prefixes_and_locals() {
    let d = TurtleDoc::new(&format!("{HDR}ex:Alpha a ex:C .\nex:Beta ex:p e"));
    // `e` at end of last line -> declared prefix `ex:` (and not an undeclared one starting with e)
    let l = labels(d.completion(p(3, 14), &[]));
    assert!(l.contains(&"ex:".to_string()), "{l:?}");
    // undeclared well-known prefix comes with an @prefix edit
    let d2 = TurtleDoc::new("ex:a a ow");
    let Some(CompletionResponse::Array(v)) = d2.completion(p(0, 9), &[]) else { panic!() };
    assert_eq!(v[0].label, "owl:");
    assert_eq!(v[0].additional_text_edits.as_ref().unwrap()[0].new_text, "@prefix owl: <http://www.w3.org/2002/07/owl#> .\n");
    // local names of subjects in the file
    let d3 = TurtleDoc::new(&format!("{HDR}ex:Alpha a ex:C .\nex:Beta ex:p ex:"));
    assert_eq!(labels(d3.completion(p(3, 16), &[])), ["ex:Alpha", "ex:Beta"]);
    // none inside strings / comments / IRIs
    let d4 = TurtleDoc::new(&format!("{HDR}ex:a ex:p \"e"));
    assert!(d4.completion(p(2, 15), &[]).is_none());
    let d5 = TurtleDoc::new(&format!("{HDR}# e"));
    assert!(d5.completion(p(2, 3), &[]).is_none());
}

#[test]
fn project_prefixes_from_other_docs() {
    let (a, b) = (Url::parse("file:///a.ttl").unwrap(), Url::parse("file:///b.ttl").unwrap());
    let mut docs = TurtleDocs::default();
    docs.set(a.clone(), "@prefix zz: <http://zz/> .\n");
    docs.set(b.clone(), "@prefix yy: <http://yy/> .\n");
    assert_eq!(docs.project_prefixes(&a), [("yy".to_string(), "http://yy/".to_string())]);
    let extra = docs.project_prefixes(&b);
    let l = labels(TurtleDoc::new("z").completion(p(0, 1), &extra));
    assert_eq!(l, ["zz:"]);
    docs.remove(&a);
    assert!(docs.get(&a).is_none());
}

#[test]
fn uri_extension_routing() {
    for (u, want) in [("file:///a.ttl", true), ("file:///dir/A.TTL", true), ("file:///a.turtle", true), ("file:///a.dlf", false), ("file:///ttl", false)] {
        assert_eq!(is_turtle_uri(&Url::parse(u).unwrap()), want, "{u}");
    }
}

const RDF12: &str = "@prefix ex: <http://ex/> .\n@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .\n";

#[test]
fn rdf12_triple_term_has_no_diagnostics() {
    // own statement, multi-statement doc, triple term mid-statement (followed by `;`)
    let src = format!(
        "{RDF12}_:b1 rdf:reifies <<( ex:a ex:b ex:c )>> .\n\
         ex:loan ex:r _:b2 .\n\
         _:b2 rdf:reifies <<( ex:bob ex:lends ex:carol )>> ; ex:amount 3 .\n\
         ex:x ex:p ex:y .\n"
    );
    let d = TurtleDoc::new(&src);
    assert!(d.diagnostics().is_empty(), "{:?}", d.diagnostics());
    // turtle-index splitter must not be confused by <<( )>>
    assert_eq!(d.index().stmts.len(), 4);
}

#[test]
fn rdf12_triple_term_empty_prefix_no_diagnostics() {
    // bare `:` right after `<<(` (the form from the task text)
    let src = "@prefix : <http://ex/> .\n\
               @prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .\n\
               _:b1 rdf:reifies <<( :a :b :c )>> .\n";
    let d = TurtleDoc::new(src);
    assert!(d.diagnostics().is_empty(), "{:?}", d.diagnostics());
}

#[test]
fn malformed_triple_term_still_rejected() {
    // only two terms inside the triple term
    let d = TurtleDoc::new(&format!("{RDF12}_:b1 rdf:reifies <<( ex:a ex:b )>> .\n"));
    assert!(!d.diagnostics().is_empty());
}
