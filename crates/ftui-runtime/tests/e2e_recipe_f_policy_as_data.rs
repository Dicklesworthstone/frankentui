#![cfg(feature = "experimental")]
#![forbid(unsafe_code)]

//! E2E integration test for Recipe F: Policy-as-Data Controllers.
//!
//! Validates policy loading, shadow-running against baked-in defaults,
//! progressive delivery stages, signature verification fallback, and
//! JSONL structured logging for every decision point.

use std::io::Write;
use std::time::Duration;

use ftui_render::budget::BudgetController;
use ftui_runtime::policy_config::PolicyConfig;
use ftui_runtime::policy_registry::{PolicyRegistry, STANDARD_POLICY};

// ── JSONL Event ─────────────────────────────────────────────────────────────

#[derive(serde::Serialize)]
struct PolicyDecisionEvent {
    event: &'static str,
    frame_id: u64,
    policy_source: String,
    delivery_stage: String,
    decision_point: &'static str,
    loaded_action: String,
    baked_in_action: String,
    divergence: bool,
    divergence_reason: Option<String>,
    policy_version: String,
    signature_valid: bool,
    fallback_triggered: bool,
    frame_time_ms: f64,
}

// ── Delivery Stage ──────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeliveryStage {
    Shadow,  // 100% baked-in, log divergences
    Canary,  // 90% baked-in, 10% loaded
    Ramp,    // 50/50
    Default, // 100% loaded
}

impl DeliveryStage {
    fn as_str(self) -> &'static str {
        match self {
            Self::Shadow => "shadow",
            Self::Canary => "canary",
            Self::Ramp => "ramp",
            Self::Default => "default",
        }
    }

    /// Return the fraction of decisions served by the loaded policy.
    fn loaded_fraction(self) -> f64 {
        match self {
            Self::Shadow => 0.0,
            Self::Canary => 0.10,
            Self::Ramp => 0.50,
            Self::Default => 1.0,
        }
    }

    /// Determine which source to use for a given frame.
    fn source_for_frame(self, frame: u64) -> &'static str {
        let fraction = self.loaded_fraction();
        if fraction >= 1.0 {
            "loaded"
        } else if fraction <= 0.0 {
            "baked_in"
        } else {
            // Deterministic split: use loaded for first N% of a 100-frame window
            let bucket = frame % 100;
            if (bucket as f64) < fraction * 100.0 {
                "loaded"
            } else {
                "baked_in"
            }
        }
    }
}

// ── Policy Artifact ─────────────────────────────────────────────────────────

struct PolicyArtifact {
    config: PolicyConfig,
    version: String,
    signature: Vec<u8>,
}

impl PolicyArtifact {
    fn new(config: PolicyConfig, version: &str) -> Self {
        // Simple test signature: hash of version string
        let sig = version.as_bytes().to_vec();
        Self {
            config,
            version: version.to_string(),
            signature: sig,
        }
    }

    fn verify_signature(&self) -> bool {
        // Verify: signature must equal version bytes (simple test scheme)
        self.signature == self.version.as_bytes()
    }

    fn corrupt_signature(&mut self) {
        if let Some(b) = self.signature.first_mut() {
            *b ^= 0xFF;
        }
    }
}

// ── Shadow Runner ───────────────────────────────────────────────────────────

struct RecipeFController {
    registry: PolicyRegistry,
    events: Vec<PolicyDecisionEvent>,
    frame_id: u64,
    stage: DeliveryStage,
    artifact: PolicyArtifact,
    fallback_active: bool,
    /// Production budget controller for the loaded policy.
    budget_loaded: BudgetController,
    /// Production budget controller for the baked-in policy (shadow).
    budget_baked_in: BudgetController,
}

impl RecipeFController {
    fn new(artifact: PolicyArtifact) -> Self {
        let registry = PolicyRegistry::new();

        // Register loaded policy
        registry
            .register("loaded", artifact.config.clone())
            .expect("register loaded policy");

        // Build production budget controller configs
        let loaded_budget_config = artifact.config.to_budget_controller_config();
        let baked_in_budget_config = PolicyConfig::default().to_budget_controller_config();

        Self {
            registry,
            events: Vec::new(),
            frame_id: 0,
            stage: DeliveryStage::Shadow,
            artifact,
            fallback_active: false,
            budget_loaded: BudgetController::new(loaded_budget_config),
            budget_baked_in: BudgetController::new(baked_in_budget_config),
        }
    }

    fn set_stage(&mut self, stage: DeliveryStage) {
        self.stage = stage;
        if stage == DeliveryStage::Default {
            let _ = self.registry.set_active("loaded");
        } else {
            let _ = self.registry.set_active(STANDARD_POLICY);
        }
    }

    fn tick(&mut self, frame_time_ms: f64) {
        self.frame_id += 1;
        let frame_duration =
            Duration::from_micros((frame_time_ms * 1000.0).round().max(0.0) as u64);

        // Check signature validity
        let sig_valid = self.artifact.verify_signature();
        if !sig_valid && !self.fallback_active {
            self.fallback_active = true;
            let _ = self.registry.set_active(STANDARD_POLICY);
        }

        // Feed observations to both production budget controllers
        let loaded_decision = self.budget_loaded.update(frame_duration);
        let baked_in_decision = self.budget_baked_in.update(frame_duration);

        let loaded_action = loaded_decision.as_str().to_string();
        let baked_in_action = baked_in_decision.as_str().to_string();

        let divergence = loaded_action != baked_in_action;
        let divergence_reason = if divergence {
            Some(format!(
                "loaded={}, baked_in={}",
                loaded_action, baked_in_action
            ))
        } else {
            None
        };

        // Determine active source based on stage
        let policy_source = if self.fallback_active {
            "baked_in".to_string()
        } else {
            self.stage.source_for_frame(self.frame_id).to_string()
        };

        self.events.push(PolicyDecisionEvent {
            event: "recipe_f_policy",
            frame_id: self.frame_id,
            policy_source,
            delivery_stage: self.stage.as_str().to_string(),
            decision_point: "budget_decision",
            loaded_action,
            baked_in_action,
            divergence,
            divergence_reason,
            policy_version: self.artifact.version.clone(),
            signature_valid: sig_valid,
            fallback_triggered: self.fallback_active,
            frame_time_ms,
        });
    }

    fn write_jsonl(&self, out: &mut impl Write) {
        for event in &self.events {
            let line = serde_json::to_string(event).expect("serialize event");
            writeln!(out, "{line}").expect("write event");
        }
    }
}

// ── Tests ───────────────────────────────────────────────────────────────────

fn make_loaded_policy() -> PolicyConfig {
    let mut config = PolicyConfig::default();
    // Distinct BudgetController-mapped parameters so loaded genuinely diverges
    // from baked-in defaults under overload/recovery, plus conformal/cascade knobs.
    config.conformal.alpha = 0.03;
    config.cascade.recovery_threshold = 8;
    config.cascade.degradation_floor = ftui_render::budget::DegradationLevel::NoStyling;
    config.frame_guard.fallback_budget_us = 14_000.0;
    config.pid.kp = 1.2;
    config.eprocess_budget.alpha = 0.2;
    config.eprocess_budget.warmup_frames = 3;
    config
}

#[test]
fn e2e_full_progressive_delivery() {
    let artifact = PolicyArtifact::new(make_loaded_policy(), "v1.0.0");
    let mut ctrl = RecipeFController::new(artifact);

    // Stage 1: Shadow (20 frames)
    ctrl.set_stage(DeliveryStage::Shadow);
    for _ in 0..20 {
        ctrl.tick(10.0);
    }

    // Stage 2: Canary (20 frames)
    ctrl.set_stage(DeliveryStage::Canary);
    for _ in 0..20 {
        ctrl.tick(10.0);
    }

    // Stage 3: Ramp (20 frames)
    ctrl.set_stage(DeliveryStage::Ramp);
    for _ in 0..20 {
        ctrl.tick(10.0);
    }

    // Stage 4: Default (20 frames)
    ctrl.set_stage(DeliveryStage::Default);
    for _ in 0..20 {
        ctrl.tick(10.0);
    }

    assert_eq!(ctrl.events.len(), 80);

    // Verify stages logged correctly
    for ev in &ctrl.events[..20] {
        assert_eq!(ev.delivery_stage, "shadow");
    }
    for ev in &ctrl.events[20..40] {
        assert_eq!(ev.delivery_stage, "canary");
    }
    for ev in &ctrl.events[40..60] {
        assert_eq!(ev.delivery_stage, "ramp");
    }
    for ev in &ctrl.events[60..80] {
        assert_eq!(ev.delivery_stage, "default");
    }

    let mut jsonl = Vec::new();
    ctrl.write_jsonl(&mut jsonl);
    let content = String::from_utf8(jsonl).expect("valid UTF-8 JSONL");
    assert_eq!(content.lines().count(), 80);
}

#[test]
fn shadow_mode_logs_divergences_without_affecting_rendering() {
    let artifact = PolicyArtifact::new(make_loaded_policy(), "v1.0.0");
    let mut ctrl = RecipeFController::new(artifact);

    ctrl.set_stage(DeliveryStage::Shadow);

    // Exercise overload + recovery so loaded diverges from baked-in while
    // shadow mode still serves 100% baked_in.
    for _ in 0..20 {
        ctrl.tick(20.0);
    }
    for _ in 0..10 {
        ctrl.tick(8.0);
    }

    for ev in &ctrl.events {
        assert_eq!(
            ev.policy_source, "baked_in",
            "shadow mode should use baked_in"
        );
        assert_eq!(ev.delivery_stage, "shadow");
    }
    let divergences = ctrl.events.iter().filter(|e| e.divergence).count();
    assert!(
        divergences > 0,
        "shadow mode should observe and log divergences between loaded and baked-in policies"
    );
}

#[test]
fn canary_mode_serves_loaded_for_10_percent() {
    let artifact = PolicyArtifact::new(make_loaded_policy(), "v1.0.0");
    let mut ctrl = RecipeFController::new(artifact);

    ctrl.set_stage(DeliveryStage::Canary);

    for _ in 0..100 {
        ctrl.tick(10.0);
    }

    let loaded_count = ctrl
        .events
        .iter()
        .filter(|e| e.policy_source == "loaded")
        .count();
    let baked_in_count = ctrl
        .events
        .iter()
        .filter(|e| e.policy_source == "baked_in")
        .count();

    assert_eq!(loaded_count, 10, "canary should serve 10% loaded");
    assert_eq!(baked_in_count, 90, "canary should serve 90% baked_in");
}

#[test]
fn ramp_mode_serves_loaded_for_50_percent() {
    let artifact = PolicyArtifact::new(make_loaded_policy(), "v1.0.0");
    let mut ctrl = RecipeFController::new(artifact);

    ctrl.set_stage(DeliveryStage::Ramp);

    for _ in 0..100 {
        ctrl.tick(10.0);
    }

    let loaded_count = ctrl
        .events
        .iter()
        .filter(|e| e.policy_source == "loaded")
        .count();

    assert_eq!(loaded_count, 50, "ramp should serve 50% loaded");
}

#[test]
fn default_mode_serves_all_loaded() {
    let artifact = PolicyArtifact::new(make_loaded_policy(), "v1.0.0");
    let mut ctrl = RecipeFController::new(artifact);

    ctrl.set_stage(DeliveryStage::Default);

    for _ in 0..20 {
        ctrl.tick(10.0);
    }

    for ev in &ctrl.events {
        assert_eq!(ev.policy_source, "loaded", "default mode should use loaded");
    }
}

#[test]
fn signature_failure_triggers_immediate_fallback() {
    let artifact = PolicyArtifact::new(make_loaded_policy(), "v1.0.0");
    // Don't corrupt yet — first establish loaded policy is active
    let mut ctrl = RecipeFController::new(artifact);

    ctrl.set_stage(DeliveryStage::Default);

    // 5 normal frames
    for _ in 0..5 {
        ctrl.tick(10.0);
    }

    // Verify loaded is active
    assert!(!ctrl.fallback_active);
    for ev in &ctrl.events {
        assert!(ev.signature_valid);
        assert!(!ev.fallback_triggered);
    }

    // Corrupt the signature
    ctrl.artifact.corrupt_signature();

    // Next frame should trigger fallback
    ctrl.tick(10.0);

    let last = ctrl.events.last().unwrap();
    assert!(!last.signature_valid, "signature should be invalid");
    assert!(last.fallback_triggered, "fallback should be triggered");
    assert_eq!(
        last.policy_source, "baked_in",
        "should fall back to baked_in"
    );

    // Subsequent frames stay in fallback
    ctrl.tick(10.0);
    ctrl.tick(10.0);

    for ev in ctrl.events.iter().skip(6) {
        assert!(ev.fallback_triggered);
        assert_eq!(ev.policy_source, "baked_in");
    }
}

#[test]
fn fallback_within_one_frame() {
    let artifact = PolicyArtifact::new(make_loaded_policy(), "v1.0.0");
    let mut ctrl = RecipeFController::new(artifact);

    ctrl.set_stage(DeliveryStage::Default);
    ctrl.tick(10.0);
    assert!(!ctrl.fallback_active);

    // Corrupt and tick
    ctrl.artifact.corrupt_signature();
    ctrl.tick(10.0);

    // The very first frame after corruption should show fallback
    assert!(ctrl.fallback_active);
    let last = ctrl.events.last().unwrap();
    assert!(last.fallback_triggered);
}

#[test]
fn no_dropped_frames_during_fallback() {
    let artifact = PolicyArtifact::new(make_loaded_policy(), "v1.0.0");
    let mut ctrl = RecipeFController::new(artifact);

    ctrl.set_stage(DeliveryStage::Default);

    // 10 frames pre-fallback
    for _ in 0..10 {
        ctrl.tick(10.0);
    }

    // Corrupt and run 10 more frames
    ctrl.artifact.corrupt_signature();
    for _ in 0..10 {
        ctrl.tick(10.0);
    }

    // All 20 frames should be logged (no gaps)
    assert_eq!(ctrl.events.len(), 20);
    for (i, ev) in ctrl.events.iter().enumerate() {
        assert_eq!(
            ev.frame_id,
            (i + 1) as u64,
            "frame IDs should be sequential"
        );
    }
}

#[test]
fn default_policy_matches_baked_in_behavior() {
    // When loaded policy == default, there should be zero divergences
    let artifact = PolicyArtifact::new(PolicyConfig::default(), "v1.0.0-default");
    let mut ctrl = RecipeFController::new(artifact);

    ctrl.set_stage(DeliveryStage::Shadow);
    for _ in 0..50 {
        ctrl.tick(10.0);
    }

    let divergences = ctrl.events.iter().filter(|e| e.divergence).count();
    assert_eq!(
        divergences, 0,
        "default policy should produce zero divergences vs baked-in"
    );
}

#[test]
fn loaded_policy_divergence_logged() {
    // Create a policy with faster overload detection (shorter warmup + higher PID gain + higher alpha)
    let mut loaded = PolicyConfig::default();
    loaded.pid.kp = 1.2;
    loaded.eprocess_budget.alpha = 0.2;
    loaded.eprocess_budget.warmup_frames = 3;

    let artifact = PolicyArtifact::new(loaded, "v2.0.0-aggressive");
    let mut ctrl = RecipeFController::new(artifact);

    ctrl.set_stage(DeliveryStage::Shadow);

    // Feed slow frames then fast frames so aggressive loaded policy degrades earlier than baked-in
    for _ in 0..25 {
        ctrl.tick(22.0);
    }
    for _ in 0..25 {
        ctrl.tick(8.0);
    }

    let divergences = ctrl.events.iter().filter(|e| e.divergence).count();
    assert!(
        divergences > 0,
        "aggressive loaded policy should diverge from baked-in defaults during overload/recovery"
    );
}

#[test]
fn policy_registry_integration() {
    let artifact = PolicyArtifact::new(make_loaded_policy(), "v1.0.0");
    let ctrl = RecipeFController::new(artifact);

    // Registry should have both policies
    let names = ctrl.registry.list();
    assert!(names.contains(&"standard".to_string()));
    assert!(names.contains(&"loaded".to_string()));

    // Standard should be active initially
    assert_eq!(ctrl.registry.active_name(), STANDARD_POLICY);

    // Can switch to loaded
    let event = ctrl.registry.set_active("loaded").unwrap();
    assert_eq!(event.old_name, "standard");
    assert_eq!(event.new_name, "loaded");

    // Can switch back
    let event = ctrl.registry.set_active(STANDARD_POLICY).unwrap();
    assert_eq!(event.old_name, "loaded");
    assert_eq!(event.new_name, "standard");
}

#[test]
fn policy_artifact_is_data_only() {
    let config = make_loaded_policy();
    let artifact = PolicyArtifact::new(config.clone(), "v1.0.0");

    // Verify artifact contains only data (no executable code)
    assert_eq!(artifact.version, "v1.0.0");
    assert!(artifact.verify_signature());

    // Config values are plain data (including BudgetController-mapped overrides)
    assert!((artifact.config.conformal.alpha - 0.03).abs() < f64::EPSILON);
    assert_eq!(artifact.config.cascade.recovery_threshold, 8);
    assert_eq!(
        artifact.config.cascade.degradation_floor,
        ftui_render::budget::DegradationLevel::NoStyling
    );
    assert!((artifact.config.frame_guard.fallback_budget_us - 14_000.0).abs() < f64::EPSILON);
    assert!((artifact.config.pid.kp - 1.2).abs() < f64::EPSILON);
    assert!((artifact.config.eprocess_budget.alpha - 0.2).abs() < f64::EPSILON);
    assert_eq!(artifact.config.eprocess_budget.warmup_frames, 3);
}

#[test]
fn progressive_delivery_stages_in_order() {
    let artifact = PolicyArtifact::new(make_loaded_policy(), "v1.0.0");
    let mut ctrl = RecipeFController::new(artifact);

    let stages = [
        DeliveryStage::Shadow,
        DeliveryStage::Canary,
        DeliveryStage::Ramp,
        DeliveryStage::Default,
    ];

    for &stage in &stages {
        ctrl.set_stage(stage);
        ctrl.tick(10.0);
    }

    let stage_names: Vec<&str> = ctrl
        .events
        .iter()
        .map(|e| e.delivery_stage.as_str())
        .collect();
    assert_eq!(stage_names, vec!["shadow", "canary", "ramp", "default"]);
}

#[test]
fn jsonl_schema_compliance() {
    let artifact = PolicyArtifact::new(make_loaded_policy(), "v1.0.0");
    let mut ctrl = RecipeFController::new(artifact);

    ctrl.set_stage(DeliveryStage::Shadow);
    // Drive enough overload ticks to observe at least one diverging decision
    for _ in 0..6 {
        ctrl.tick(22.0);
    }
    ctrl.set_stage(DeliveryStage::Default);
    ctrl.tick(12.0);
    ctrl.artifact.corrupt_signature();
    ctrl.tick(14.0);

    let mut jsonl = Vec::new();
    ctrl.write_jsonl(&mut jsonl);

    let content = String::from_utf8(jsonl).expect("valid UTF-8 JSONL");
    let lines: Vec<&str> = content.lines().collect();
    assert_eq!(lines.len(), 8);

    let mut saw_divergence = false;
    for (i, line) in lines.iter().enumerate() {
        let v: serde_json::Value =
            serde_json::from_str(line).unwrap_or_else(|e| panic!("parse JSON line {i}: {e}"));

        assert_eq!(v["event"], "recipe_f_policy", "line {i}: event");
        assert!(v["frame_id"].is_u64(), "line {i}: frame_id");
        assert!(v["policy_source"].is_string(), "line {i}: policy_source");
        assert!(v["delivery_stage"].is_string(), "line {i}: delivery_stage");
        assert_eq!(
            v["decision_point"], "budget_decision",
            "line {i}: decision_point"
        );
        assert!(v["loaded_action"].is_string(), "line {i}: loaded_action");
        assert!(
            v["baked_in_action"].is_string(),
            "line {i}: baked_in_action"
        );
        assert!(v["divergence"].is_boolean(), "line {i}: divergence");
        if v["divergence"] == true {
            saw_divergence = true;
            assert!(
                v["divergence_reason"]
                    .as_str()
                    .is_some_and(|s| s.contains("loaded=") && s.contains("baked_in=")),
                "line {i}: diverging frame must include structured divergence_reason"
            );
        } else {
            assert!(
                v["divergence_reason"].is_null(),
                "line {i}: non-diverging frame must omit divergence_reason"
            );
        }
        assert!(v["policy_version"].is_string(), "line {i}: policy_version");
        assert!(
            v["signature_valid"].is_boolean(),
            "line {i}: signature_valid"
        );
        assert!(
            v["fallback_triggered"].is_boolean(),
            "line {i}: fallback_triggered"
        );
        assert!(v["frame_time_ms"].is_f64(), "line {i}: frame_time_ms");
    }
    assert!(
        saw_divergence,
        "schema fixture must cover a diverging frame"
    );

    // Final line should have signature_valid=false and fallback_triggered=true
    let v: serde_json::Value = serde_json::from_str(lines.last().unwrap()).unwrap();
    assert_eq!(v["signature_valid"], false);
    assert_eq!(v["fallback_triggered"], true);
}

#[test]
fn no_panics_full_scenario() {
    let artifact = PolicyArtifact::new(make_loaded_policy(), "v1.0.0");
    let mut ctrl = RecipeFController::new(artifact);

    // Full progression with varied frame times
    for stage in &[
        DeliveryStage::Shadow,
        DeliveryStage::Canary,
        DeliveryStage::Ramp,
        DeliveryStage::Default,
    ] {
        ctrl.set_stage(*stage);
        for i in 0..25 {
            let time = 8.0 + (i as f64 % 10.0);
            ctrl.tick(time);
        }
    }

    // Signature failure
    ctrl.artifact.corrupt_signature();
    for _ in 0..10 {
        ctrl.tick(10.0);
    }

    assert_eq!(ctrl.events.len(), 110);
}
