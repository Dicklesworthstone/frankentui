#![no_main]

use std::time::Duration;

use arbitrary::Arbitrary;
use ftui_core::caps_probe::{
    CapabilityLedger, CapabilityProber, EvidenceSource, ProbeableCapability,
    decrpm_status_supported, parse_cpr_response, parse_decrpm_response, scroll_region_verdict,
    sync_output_from_decrpm,
};
use ftui_core::terminal_capabilities::TerminalCapabilities;
use libfuzzer_sys::fuzz_target;

#[derive(Debug, Arbitrary)]
struct CapsProbeInput {
    rows: u16,
    region_bottom: u16,
    chunks: Vec<Vec<u8>>,
    evidence_weights: Vec<i8>,
}

fuzz_target!(|data: &[u8]| {
    // 1. Direct raw response parsers.
    if data.len() <= 4096 {
        let _ = sync_output_from_decrpm(data);
        if let Some((_mode, status)) = parse_decrpm_response(data) {
            let _ = decrpm_status_supported(status);
        }
        let _ = parse_cpr_response(data);
        let _ = scroll_region_verdict(24, 18, Some(data));
    }

    // 2. Structured CapabilityProber + CapabilityLedger state-machine fuzzing.
    if let Ok(input) = arbitrary::Unstructured::new(data).arbitrary::<CapsProbeInput>() {
        let mut caps = TerminalCapabilities::basic();
        let mut prober = CapabilityProber::new(Duration::from_millis(50));
        let mut sink = Vec::new();
        let _ = prober.send_all_probes(&caps, &mut sink);
        for chunk in input.chunks.iter().take(16) {
            if chunk.len() <= 512 {
                prober.process_response(chunk);
                let _ = scroll_region_verdict(input.rows, input.region_bottom, Some(chunk));
            }
        }
        prober.check_timeouts();
        prober.apply_upgrades(&mut caps);

        let mut ledger = CapabilityLedger::new(ProbeableCapability::SynchronizedOutput);
        for &w in input.evidence_weights.iter().take(16) {
            let weight = f64::from(w) / 10.0;
            ledger.record(EvidenceSource::DecrpmResponse, weight);
        }
        let _ = ledger.probability();
    }
});
