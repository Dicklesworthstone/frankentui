#![forbid(unsafe_code)]
#![cfg(feature = "markdown-diagram")]

//! UCR-27 acceptance tests for `ftui-extras` using the shared `franken_markdown`
//! parser and `frankenmermaid` bounded `DisplayList` v1 emitter.

use ftui_core::geometry::Rect;
use ftui_core::text_width::display_width;
use ftui_extras::markdown::{
    MarkdownRenderTrace, MarkdownRenderer, RenderedBlockKind, SHARED_MARKDOWN_PARSER_ID,
};
use ftui_extras::mermaid_display_list::{
    DisplayListBudget, DisplayListError, SHARED_MERMAID_RENDERER_ID, SharedMermaidConfig,
    SharedMermaidError, default_embedded_budget, render_mermaid_display_list,
};

const MIXED_DOCUMENT: &str = "\
# Shared Pipeline — 日本語 & العربية

Read [FrankenOS Docs](https://frankenos.dev/docs) with **bold** café 🦀 text.

```rust
fn shared_pipeline() -> &'static str {
    \"franken_markdown + frankenmermaid\"
}
```

```mermaid
flowchart LR
  subgraph Core[Core Engine]
    P[Parser] -->|AST| L[Layout]
  end
  L -->|DisplayList| R[Terminal]
  classDef accent fill:#fde68a,stroke:#b45309,color:#1f2937
  class R accent
```

Trailing summary after [UCR-27](https://frankenos.dev/ucr27).
";

struct PinnedExpectation {
    parser_id: &'static str,
    diagram_renderer_id: &'static str,
    block_kinds: Vec<RenderedBlockKind>,
    block_prefixes: Vec<&'static str>,
    link_dests: Vec<&'static str>,
}

fn verify_against_pinned(
    trace: &MarkdownRenderTrace,
    source: &str,
    expected: &PinnedExpectation,
) -> Result<(), String> {
    if trace.parser_id != expected.parser_id {
        return Err(format!(
            "parser_id mismatch: expected `{}`, observed `{}`",
            expected.parser_id, trace.parser_id
        ));
    }
    if trace.diagram_renderer_id != Some(expected.diagram_renderer_id) {
        return Err(format!(
            "diagram_renderer_id mismatch: expected `Some({})`, observed `{:?}`",
            expected.diagram_renderer_id, trace.diagram_renderer_id
        ));
    }
    if trace.blocks.len() != expected.block_kinds.len() {
        return Err(format!(
            "block count mismatch: expected {}, observed {}",
            expected.block_kinds.len(),
            trace.blocks.len()
        ));
    }
    let mut prev_line_end = 0_usize;
    for (idx, block) in trace.blocks.iter().enumerate() {
        if block.draw_order != idx {
            return Err(format!(
                "blocks[{idx}].draw_order mismatch: expected {idx}, observed {}",
                block.draw_order
            ));
        }
        if block.kind != expected.block_kinds[idx] {
            return Err(format!(
                "blocks[{idx}].kind mismatch: expected {:?}, observed {:?}",
                expected.block_kinds[idx], block.kind
            ));
        }
        let slice = source
            .get(block.source_range.clone())
            .ok_or_else(|| format!("blocks[{idx}].source_range invalid UTF-8 range"))?;
        if !slice.trim_start().starts_with(expected.block_prefixes[idx]) {
            return Err(format!(
                "blocks[{idx}].source_range slice `{slice:?}` did not start with `{}`",
                expected.block_prefixes[idx]
            ));
        }
        if block.line_range.start < prev_line_end || block.line_range.is_empty() {
            return Err(format!(
                "blocks[{idx}].line_range {:?} broke monotonic draw order (prev_end={prev_line_end})",
                block.line_range
            ));
        }
        prev_line_end = block.line_range.end;
    }
    let observed_dests: Vec<&str> = trace.links.iter().map(|l| l.dest.as_str()).collect();
    if observed_dests != expected.link_dests {
        return Err(format!(
            "links mismatch: expected {:?}, observed {:?}",
            expected.link_dests, observed_dests
        ));
    }
    Ok(())
}

fn plain_lines(text: &ftui_text::text::Text<'_>) -> Vec<String> {
    text.lines()
        .iter()
        .map(|line| line.spans().iter().map(|s| s.content.as_ref()).collect())
        .collect()
}

#[test]
fn mixed_unicode_links_code_and_diagram_matches_pinned_expectations_at_two_widths() {
    let expected = PinnedExpectation {
        parser_id: SHARED_MARKDOWN_PARSER_ID,
        diagram_renderer_id: SHARED_MERMAID_RENDERER_ID,
        block_kinds: vec![
            RenderedBlockKind::Heading(1),
            RenderedBlockKind::Paragraph,
            RenderedBlockKind::CodeBlock {
                lang: Some(String::from("rust")),
            },
            RenderedBlockKind::MermaidDiagram,
            RenderedBlockKind::Paragraph,
        ],
        block_prefixes: vec![
            "# Shared Pipeline",
            "Read [FrankenOS Docs]",
            "```rust",
            "```mermaid",
            "Trailing summary",
        ],
        link_dests: vec!["https://frankenos.dev/docs", "https://frankenos.dev/ucr27"],
    };

    let wide = MarkdownRenderer::default()
        .viewport_width(80)
        .render_traced(MIXED_DOCUMENT);
    let wide_repeat = MarkdownRenderer::default()
        .viewport_width(80)
        .render_traced(MIXED_DOCUMENT);
    let narrow = MarkdownRenderer::default()
        .viewport_width(36)
        .render_traced(MIXED_DOCUMENT);

    verify_against_pinned(&wide.trace, MIXED_DOCUMENT, &expected)
        .unwrap_or_else(|err| panic!("wide_80 failed pinned check: {err}"));
    verify_against_pinned(&narrow.trace, MIXED_DOCUMENT, &expected)
        .unwrap_or_else(|err| panic!("narrow_36 failed pinned check: {err}"));

    // Determinism across repeated runs.
    assert_eq!(wide.trace, wide_repeat.trace);
    assert_eq!(plain_lines(&wide.text), plain_lines(&wide_repeat.text));

    // Exact source byte ranges and draw order stay invariant across viewport widths.
    let wide_ranges: Vec<_> = wide
        .trace
        .blocks
        .iter()
        .map(|b| (b.draw_order, b.source_range.clone()))
        .collect();
    let narrow_ranges: Vec<_> = narrow
        .trace
        .blocks
        .iter()
        .map(|b| (b.draw_order, b.source_range.clone()))
        .collect();
    assert_eq!(wide_ranges, narrow_ranges);

    // Both viewports use the exact same logical frankenmermaid display list while adapting rasterization.
    assert_eq!(wide.trace.diagrams.len(), 1);
    assert_eq!(narrow.trace.diagrams.len(), 1);
    let wide_diag = &wide.trace.diagrams[0];
    let narrow_diag = &narrow.trace.diagrams[0];
    assert!(wide_diag.accepted && narrow_diag.accepted);
    assert_eq!(wide_diag.renderer_id, SHARED_MERMAID_RENDERER_ID);
    assert_eq!(narrow_diag.renderer_id, SHARED_MERMAID_RENDERER_ID);
    assert!(wide_diag.display_list_digest.is_some());
    assert_eq!(
        wide_diag.display_list_digest,
        narrow_diag.display_list_digest
    );
    assert_eq!(wide_diag.viewport.0, 80);
    assert_eq!(narrow_diag.viewport.0, 36);
    assert!(wide_diag.command_count > 0);
    assert_eq!(wide_diag.command_count, narrow_diag.command_count);

    // Diagram lines obey exact viewport width clipping at both widths, and Unicode text survives.
    let wide_lines = plain_lines(&wide.text);
    let narrow_lines = plain_lines(&narrow.text);
    for idx in wide_diag.line_range.clone() {
        assert!(
            display_width(&wide_lines[idx]) <= 80,
            "wide diagram line {idx} overflowed width 80: {:?}",
            wide_lines[idx]
        );
    }
    for idx in narrow_diag.line_range.clone() {
        assert!(
            display_width(&narrow_lines[idx]) <= 36,
            "narrow diagram line {idx} overflowed width 36: {:?}",
            narrow_lines[idx]
        );
    }

    let wide_joined = wide_lines.join("\n");
    let narrow_joined = narrow_lines.join("\n");
    for needle in [
        "日本語",
        "العربية",
        "café",
        "🦀",
        "FrankenOS Docs",
        "fn shared_pipeline()",
        "Trailing summary",
        "UCR-27",
    ] {
        assert!(
            wide_joined.contains(needle),
            "wide output missing `{needle}`"
        );
        assert!(
            narrow_joined.contains(needle),
            "narrow output missing `{needle}`"
        );
    }
    // Raw Mermaid edge syntax must not leak into rendered diagram lines.
    assert!(!wide_joined.contains("-->|DisplayList|"));
    assert!(!narrow_joined.contains("-->|DisplayList|"));
}

#[test]
fn malformed_and_over_budget_diagrams_fail_atomically_within_resource_limits() {
    // 1. Malformed init directive
    let broken_init = "\
Lead paragraph.

```mermaid
%%{init: {broken json}%%
flowchart LR
  A[Alpha] --> B[Beta]
```

Footer paragraph.
";
    let res = MarkdownRenderer::default()
        .viewport_width(48)
        .render_traced(broken_init);
    assert_eq!(res.trace.diagrams.len(), 1);
    let d = &res.trace.diagrams[0];
    assert!(!d.accepted, "broken init must be rejected atomically");
    assert!(d.display_list_digest.is_none());
    assert_eq!(d.command_count, 0);
    assert!(d.error.is_some());

    let lines = plain_lines(&res.text);
    let joined = lines.join("\n");
    assert!(joined.contains("Lead paragraph."));
    assert!(joined.contains("Mermaid rejected:"));
    assert!(joined.contains("Footer paragraph."));
    // Ensure no partial diagram nodes leaked into the rejection panel.
    assert!(!joined.contains("Alpha"));
    assert!(!joined.contains("Beta"));
    for idx in d.line_range.clone() {
        assert!(
            display_width(&lines[idx]) <= 48,
            "rejection line {idx} overflowed width 48: {:?}",
            lines[idx]
        );
    }

    // 2. Malformed empty flowchart
    let empty_flow = "```mermaid\nflowchart LR\n```\n";
    let empty_res = MarkdownRenderer::default()
        .viewport_width(48)
        .render_traced(empty_flow);
    assert_eq!(empty_res.trace.diagrams.len(), 1);
    assert!(!empty_res.trace.diagrams[0].accepted);
    assert!(empty_res.trace.diagrams[0].display_list_digest.is_none());

    // 3. Tight command budget rejection
    let tight_budget = DisplayListBudget {
        max_commands: 4,
        ..default_embedded_budget()
    };
    let budget_res = MarkdownRenderer::default()
        .viewport_width(60)
        .mermaid_budget(tight_budget)
        .render_traced(MIXED_DOCUMENT);
    assert_eq!(budget_res.trace.diagrams.len(), 1);
    assert!(!budget_res.trace.diagrams[0].accepted);
    assert!(budget_res.trace.diagrams[0].display_list_digest.is_none());
    assert!(
        budget_res.trace.diagrams[0]
            .error
            .as_deref()
            .is_some_and(|e| e.contains("budget") || e.contains("commands"))
    );

    // 4. Oversized node count exceeding default 256-node embedded budget
    let mut big = String::from("```mermaid\nflowchart LR\n");
    for idx in 0..260_usize {
        big.push_str(&format!(
            "  N{idx}[Node {idx}] --> N{}[Node {}]\n",
            idx + 1,
            idx + 1
        ));
    }
    big.push_str("```\n");
    let big_res = MarkdownRenderer::default()
        .viewport_width(60)
        .render_traced(&big);
    assert_eq!(big_res.trace.diagrams.len(), 1);
    assert!(!big_res.trace.diagrams[0].accepted);
    assert!(big_res.trace.diagrams[0].display_list_digest.is_none());
    assert!(
        big_res.trace.diagrams[0]
            .error
            .as_deref()
            .is_some_and(|e| e.contains("nodes") || e.contains("budget"))
    );
}

#[test]
fn shared_display_list_direct_consumer_honors_clip_styles_and_ascii_mode() {
    let styled_src = "\
flowchart LR
  A[Source] -->|pipe| B[StyledTarget]
  classDef hot fill:#fde68a,stroke:#b45309,color:#1f2937
  class B hot
";
    let styled_cfg = SharedMermaidConfig::default();
    let styled_out = render_mermaid_display_list(styled_src, Rect::from_size(64, 14), &styled_cfg)
        .expect("styled diagram renders");
    assert_eq!(styled_out.renderer_id, SHARED_MERMAID_RENDERER_ID);
    assert!(styled_out.draw_order.windows(2).all(|w| w[0] < w[1]));

    // Styled render carries parsed RGB fill/stroke colors from the shared display list.
    let mut saw_authored_color = false;
    for y in 0..styled_out.buffer.height() {
        for x in 0..styled_out.buffer.width() {
            if let Some(cell) = styled_out.buffer.get(x, y)
                && ((cell.fg.r() == 0xb4 && cell.fg.g() == 0x53 && cell.fg.b() == 0x09)
                    || (cell.bg.r() == 0xfd && cell.bg.g() == 0xe6 && cell.bg.b() == 0x8a))
            {
                saw_authored_color = true;
            }
        }
    }
    assert!(
        saw_authored_color,
        "styled display-list rasterization must preserve resolved RGB fill/stroke colors"
    );

    // ASCII + monochrome mode emits only ASCII glyphs and strips colors.
    let ascii_cfg = SharedMermaidConfig {
        use_unicode: false,
        apply_styling: false,
        ..SharedMermaidConfig::default()
    };
    let ascii_out = render_mermaid_display_list(styled_src, Rect::from_size(64, 14), &ascii_cfg)
        .expect("ascii diagram renders");
    for y in 0..ascii_out.buffer.height() {
        for x in 0..ascii_out.buffer.width() {
            if let Some(cell) = ascii_out.buffer.get(x, y)
                && let Some(ch) = cell.content.as_char()
            {
                assert!(
                    ch.is_ascii(),
                    "ASCII mode emitted non-ASCII char {ch:?} at ({x},{y})"
                );
            }
        }
    }

    // Empty viewport rejected cleanly.
    let empty_vp = render_mermaid_display_list(styled_src, Rect::from_size(0, 10), &styled_cfg);
    assert!(matches!(
        empty_vp,
        Err(SharedMermaidError::EmptyViewport {
            width: 0,
            height: 10
        })
    ));

    // Malformed source rejected with DisplayListError::MalformedInput.
    let bad = render_mermaid_display_list(
        "%%{init: {broken}%%\nflowchart LR\n  A --> B\n",
        Rect::from_size(40, 10),
        &styled_cfg,
    );
    assert!(matches!(
        bad,
        Err(SharedMermaidError::DisplayList(
            DisplayListError::MalformedInput { .. }
        ))
    ));
}

#[test]
fn negative_control_detects_intentional_range_order_and_engine_divergence() {
    let expected = PinnedExpectation {
        parser_id: SHARED_MARKDOWN_PARSER_ID,
        diagram_renderer_id: SHARED_MERMAID_RENDERER_ID,
        block_kinds: vec![
            RenderedBlockKind::Heading(1),
            RenderedBlockKind::Paragraph,
            RenderedBlockKind::CodeBlock {
                lang: Some(String::from("rust")),
            },
            RenderedBlockKind::MermaidDiagram,
            RenderedBlockKind::Paragraph,
        ],
        block_prefixes: vec![
            "# Shared Pipeline",
            "Read [FrankenOS Docs]",
            "```rust",
            "```mermaid",
            "Trailing summary",
        ],
        link_dests: vec!["https://frankenos.dev/docs", "https://frankenos.dev/ucr27"],
    };

    let baseline = MarkdownRenderer::default()
        .viewport_width(80)
        .render_traced(MIXED_DOCUMENT)
        .trace;
    assert!(verify_against_pinned(&baseline, MIXED_DOCUMENT, &expected).is_ok());

    // 1. Mutate parser_id -> caught
    let mut drifted = baseline.clone();
    drifted.parser_id = "legacy_parser";
    let err = verify_against_pinned(&drifted, MIXED_DOCUMENT, &expected)
        .expect_err("parser_id drift must fail");
    assert!(err.contains("parser_id"));

    // 2. Mutate draw_order -> caught
    let mut drifted = baseline.clone();
    drifted.blocks[2].draw_order = 99;
    let err = verify_against_pinned(&drifted, MIXED_DOCUMENT, &expected)
        .expect_err("draw_order drift must fail");
    assert!(err.contains("draw_order"));

    // 3. Mutate source_range -> caught
    let mut drifted = baseline.clone();
    drifted.blocks[1].source_range = 0..4;
    let err = verify_against_pinned(&drifted, MIXED_DOCUMENT, &expected)
        .expect_err("source_range drift must fail");
    assert!(err.contains("source_range"));

    // 4. Mutate link destination -> caught
    let mut drifted = baseline;
    drifted.links[0].dest = String::from("https://wrong.example/");
    let err = verify_against_pinned(&drifted, MIXED_DOCUMENT, &expected)
        .expect_err("link drift must fail");
    assert!(err.contains("links"));
}
