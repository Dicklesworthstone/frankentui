#![forbid(unsafe_code)]

//! Reproducible public-interface consumer for UCR-27 (`ftui-extras` shared
//! `franken_markdown` parser + `frankenmermaid` bounded `DisplayList` v1 path).
//!
//! Run:
//!   cargo run --locked -p ftui-extras --features markdown-diagram \
//!     --example ucr27_markdown_mermaid_consumer
//!
//! Negative control (must exit non-zero by catching an intentional expectation mismatch):
//!   cargo run --locked -p ftui-extras --features markdown-diagram \
//!     --example ucr27_markdown_mermaid_consumer -- --failing-control

use std::error::Error;
use std::process::ExitCode;

use ftui_core::text_width::display_width;
use ftui_extras::markdown::{
    MarkdownRenderer, RenderedBlockKind, SHARED_MARKDOWN_PARSER_ID, TracedMarkdownRender,
};
use ftui_extras::mermaid_display_list::{
    DisplayListBudget, SHARED_MERMAID_RENDERER_ID, default_embedded_budget,
};

const MIXED_FIXTURE: &str = "\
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

const MALFORMED_FIXTURE: &str = "\
Before broken diagram.

```mermaid
%%{init: {broken json}%%
flowchart LR
  A --> B
```

After broken diagram.
";

fn fnv1a64_hex(bytes: &[u8]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

fn verify_render(
    label: &str,
    rendered: &TracedMarkdownRender,
    expected_width: u16,
    expected_kinds: &[RenderedBlockKind],
    failing_control: bool,
) -> Result<(), String> {
    if rendered.trace.parser_id != SHARED_MARKDOWN_PARSER_ID {
        return Err(format!(
            "{label}: unexpected parser_id `{}`",
            rendered.trace.parser_id
        ));
    }
    if rendered.trace.diagram_renderer_id != Some(SHARED_MERMAID_RENDERER_ID) {
        return Err(format!(
            "{label}: unexpected diagram_renderer_id `{:?}`",
            rendered.trace.diagram_renderer_id
        ));
    }
    let observed_kinds: Vec<RenderedBlockKind> = rendered
        .trace
        .blocks
        .iter()
        .map(|b| b.kind.clone())
        .collect();
    if observed_kinds != expected_kinds {
        return Err(format!(
            "{label}: block kinds mismatch: expected {expected_kinds:?}, observed {observed_kinds:?}"
        ));
    }
    for (idx, block) in rendered.trace.blocks.iter().enumerate() {
        if block.draw_order != idx {
            return Err(format!(
                "{label}: block {idx} draw_order expected {idx}, observed {}",
                block.draw_order
            ));
        }
        if MIXED_FIXTURE.get(block.source_range.clone()).is_none() {
            return Err(format!(
                "{label}: block {idx} source_range {:?} is not valid UTF-8 slice",
                block.source_range
            ));
        }
    }
    if rendered.trace.diagrams.len() != 1 {
        return Err(format!(
            "{label}: expected 1 diagram trace, observed {}",
            rendered.trace.diagrams.len()
        ));
    }
    let diag = &rendered.trace.diagrams[0];
    if !diag.accepted || diag.display_list_digest.is_none() {
        return Err(format!("{label}: valid diagram was unexpectedly rejected"));
    }
    if diag.viewport.0 != expected_width {
        return Err(format!(
            "{label}: expected diagram width {expected_width}, observed {}",
            diag.viewport.0
        ));
    }
    for line_idx in diag.line_range.clone() {
        if let Some(line) = rendered.text.lines().get(line_idx) {
            let plain: String = line.spans().iter().map(|s| s.content.as_ref()).collect();
            let w = display_width(&plain);
            if w > usize::from(expected_width) {
                return Err(format!(
                    "{label}: diagram line {line_idx} display width {w} exceeded viewport {expected_width}"
                ));
            }
        }
    }
    if failing_control {
        let sentinel = "__INTENTIONALLY_ABSENT_UCR27_SENTINEL__";
        let all_text: String = rendered
            .text
            .lines()
            .iter()
            .flat_map(|line| line.spans().iter().map(|s| s.content.as_ref()))
            .collect();
        if !all_text.contains(sentinel) {
            return Err(format!(
                "failing-control detected expected divergence: rendered document omits `{sentinel}`"
            ));
        }
    }
    Ok(())
}

fn run(failing_control: bool) -> Result<String, Box<dyn Error>> {
    let expected_kinds = vec![
        RenderedBlockKind::Heading(1),
        RenderedBlockKind::Paragraph,
        RenderedBlockKind::CodeBlock {
            lang: Some(String::from("rust")),
        },
        RenderedBlockKind::MermaidDiagram,
        RenderedBlockKind::Paragraph,
    ];

    let wide = MarkdownRenderer::default()
        .viewport_width(80)
        .render_traced(MIXED_FIXTURE);
    let narrow = MarkdownRenderer::default()
        .viewport_width(36)
        .render_traced(MIXED_FIXTURE);

    verify_render("wide_80", &wide, 80, &expected_kinds, false)?;
    verify_render("narrow_36", &narrow, 36, &expected_kinds, failing_control)?;

    let wide_ranges: Vec<_> = wide
        .trace
        .blocks
        .iter()
        .map(|b| (b.source_range.start, b.source_range.end))
        .collect();
    let narrow_ranges: Vec<_> = narrow
        .trace
        .blocks
        .iter()
        .map(|b| (b.source_range.start, b.source_range.end))
        .collect();
    if wide_ranges != narrow_ranges {
        return Err("source byte ranges drifted across viewport widths".into());
    }

    let wide_digest = wide.trace.diagrams[0]
        .display_list_digest
        .clone()
        .unwrap_or_default();
    let narrow_digest = narrow.trace.diagrams[0]
        .display_list_digest
        .clone()
        .unwrap_or_default();
    if wide_digest != narrow_digest {
        return Err("display_list_digest drifted across viewport widths".into());
    }

    // Verify bounded atomic rejection for malformed and over-budget diagrams.
    let malformed = MarkdownRenderer::default()
        .viewport_width(60)
        .render_traced(MALFORMED_FIXTURE);
    let malformed_rejected = malformed.trace.diagrams.len() == 1
        && !malformed.trace.diagrams[0].accepted
        && malformed.trace.diagrams[0].display_list_digest.is_none();
    if !malformed_rejected {
        return Err("malformed Mermaid diagram was not rejected atomically".into());
    }

    let tight_budget = DisplayListBudget {
        max_commands: 4,
        ..default_embedded_budget()
    };
    let over_budget = MarkdownRenderer::default()
        .viewport_width(60)
        .mermaid_budget(tight_budget)
        .render_traced(MIXED_FIXTURE);
    let budget_rejected = over_budget.trace.diagrams.len() == 1
        && !over_budget.trace.diagrams[0].accepted
        && over_budget.trace.diagrams[0].display_list_digest.is_none();
    if !budget_rejected {
        return Err("over-budget Mermaid diagram was not rejected atomically".into());
    }

    let summary = serde_json::json!({
        "parser_id": wide.trace.parser_id,
        "diagram_renderer_id": wide.trace.diagram_renderer_id,
        "fixture_fnv1a64": fnv1a64_hex(MIXED_FIXTURE.as_bytes()),
        "display_list_digest": wide_digest,
        "source_ranges_identical_across_widths": true,
        "display_list_digest_identical_across_widths": true,
        "wide_viewport": wide.trace.diagrams[0].viewport,
        "narrow_viewport": narrow.trace.diagrams[0].viewport,
        "wide_total_lines": wide.text.height(),
        "narrow_total_lines": narrow.text.height(),
        "block_count": wide.trace.blocks.len(),
        "link_destinations": wide.trace.links.iter().map(|l| l.dest.as_str()).collect::<Vec<_>>(),
        "malformed_rejected_atomically": malformed_rejected,
        "over_budget_rejected_atomically": budget_rejected,
    });
    Ok(serde_json::to_string_pretty(&summary)?)
}

fn main() -> ExitCode {
    let failing_control = std::env::args().any(|arg| arg == "--failing-control");
    match run(failing_control) {
        Ok(json) => {
            println!("{json}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("{err}");
            ExitCode::FAILURE
        }
    }
}
