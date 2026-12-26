use std::collections::VecDeque;
use std::fs;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;

use tsanga::trace::EventBus;
use tsanga::types::{BrainRequest, BrainResponse, BrainStats, ChatMessage, CoreResult, ThinkingGear};
use tsanga::llm::LlmClient;
use tsanga::runtime::SessionBundle;
use tsanga::config::Config;
use tsanga::eval::EvalRunOpts;
use tsanga::eval::ab::run_suite_ab;
use tsanga::runtime::repair::run_patch_dry;
use tsanga::runtime::{RuntimeCtx, TurnContext, run_turn_dccd};

struct MockLlm {
    replies: Mutex<VecDeque<CoreResult<BrainResponse>>>,
    seen: Mutex<Vec<BrainRequest>>,
}

impl MockLlm {
    fn from_contents(items: &[&str]) -> Self {
        let queue = items
            .iter()
            .enumerate()
            .map(|(i, txt)| {
                Ok(BrainResponse {
                    content: (*txt).to_string(),
                    reasoning: String::new(),
                    finish_reason: Some("stop".into()),
                    stats: BrainStats {
                        cache_n: (i as u32) * 50,
                        prompt_n: 40,
                        prompt_ms: 5.0,
                        predicted_n: 10,
                        predicted_per_sec: 80.0,
                    },
                })
            })
            .collect();
        Self {
            replies: Mutex::new(queue),
            seen: Mutex::new(Vec::new()),
        }
    }

    fn recorded(&self) -> Vec<BrainRequest> {
        self.seen.lock().expect("lock").clone()
    }
}

impl LlmClient for MockLlm {
    fn name(&self) -> &str {
        "mock-llm"
    }

    fn is_healthy(&self) -> bool {
        true
    }

    fn complete(
        &self,
        req: &BrainRequest,
        _cancel: &AtomicBool,
        _on_chunk: &mut dyn FnMut(&str, bool),
    ) -> CoreResult<BrainResponse> {
        self.seen.lock().expect("lock").push(req.clone());
        self.replies
            .lock()
            .expect("lock")
            .pop_front()
            .unwrap_or_else(|| Err("no mock replies left".into()))
    }
}

#[test]
fn dccd_runs_unconstrained_draft_then_constrained_projection_and_repairs_schema() {
    let dir = std::env::temp_dir().join(format!("tsanga_it_dccd_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let cfg = Config::defaults(&dir);
    let mut bus = EventBus::new(None, 0).unwrap();
    let cancel = AtomicBool::new(false);
    let schema = serde_json::json!({
        "type": "object",
        "required": ["ok"],
        "properties": { "ok": { "type": "boolean" } }
    });

    let mock = MockLlm::from_contents(&[
        "Step 1: verified true.",
        r#"{"ok": "bad_type"}"#,
        r#"{"ok": true}"#,
    ]);
    let mut history: Vec<ChatMessage> = Vec::new();
    let tctx = TurnContext {
        system_prefix: None,
        context_tail: None,
        grammar: None,
        json_schema: Some(&schema),
        pin_context_in_history: false,
        seed: Some(42),
    };
    let mut rt = RuntimeCtx { engine: &mock, bus: &mut bus, cfg: &cfg, cancel: &cancel };
    let (stats, out) = run_turn_dccd(
        &mut rt,
        &mut history,
        ThinkingGear::Deep,
        &tctx,
        "Check flag",
        false,
    )
    .unwrap();

    assert_eq!(out, r#"{"ok": true}"#);
    assert_eq!(stats.predicted_n, 30);
    assert_eq!(history.len(), 2);

    let reqs = mock.recorded();
    assert_eq!(reqs.len(), 3);
    assert!(reqs[0].json_schema.is_none());
    assert!(reqs[1].json_schema.is_some());
    assert!(reqs[2].json_schema.is_some());
    assert_eq!(reqs[0].seed, Some(42));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn patch_repair_preserves_exact_first_user_prefix_and_succeeds() {
    let dir = std::env::temp_dir().join(format!("tsanga_it_patch_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("notes.txt"), "alpha\nvalue = 10\nomega\n").unwrap();

    let cfg = Config::defaults(&dir);
    let mut bundle = SessionBundle::init(&cfg, &[], Some(&dir)).unwrap();
    let mut bus = EventBus::new(None, 0).unwrap();
    let cancel = AtomicBool::new(false);

    let unchanged = r#"{"plan":"check","edits":[{"file":"notes.txt","start_line":2,"end_line":2,"replace":"value = 10"}]}"#;
    let fixed = r#"{"plan":"update value","edits":[{"file":"notes.txt","start_line":2,"end_line":2,"replace":"value = 20"}]}"#;
    let mock = MockLlm::from_contents(&[unchanged, fixed]);

    let mut rt = RuntimeCtx { engine: &mock, bus: &mut bus, cfg: &cfg, cancel: &cancel };
    let (_, res) = run_patch_dry(&mut rt, &mut bundle, false, Some(7), "Change value to 20").unwrap();
    let verified = res.unwrap();
    assert_eq!(verified.staged.len(), 1);
    assert!(verified.staged[0].new_text.contains("value = 20"));

    let reqs = mock.recorded();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0].messages[0].content, reqs[1].messages[0].content);
    assert_eq!(reqs[0].messages[1].content, reqs[1].messages[1].content);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn ab_eval_runs_end_to_end_without_gpu() {
    let dir = std::env::temp_dir().join(format!("tsanga_it_eval_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let suite_path = dir.join("mini.jsonl");
    fs::write(
        &suite_path,
        concat!(
            r#"{"id":"m1","category":"math","prompt":"Compute 6*7","schema":{"type":"object","required":["ans"],"properties":{"ans":{"type":"integer"}}},"expect_json":{"ans":42}}"#,
            "\n"
        ),
    )
    .unwrap();

    let cfg = Config::defaults(&dir);
    let mut bus = EventBus::new(None, 0).unwrap();
    let cancel = AtomicBool::new(false);
    let mock = MockLlm::from_contents(&[
        r#"{"ans": 0}"#,
        "6 * 7 = 42",
        r#"{"ans": 42}"#,
    ]);

    let mut rt = RuntimeCtx { engine: &mock, bus: &mut bus, cfg: &cfg, cancel: &cancel };
    let opts = EvalRunOpts {
        suite_path: &suite_path,
        default_project: None,
        default_capsules: &[],
        default_gear: ThinkingGear::Fast,
        out_path: None,
    };
    let report = run_suite_ab(&mut rt, &opts)
    .unwrap();
    let ab = report.ab_summary.unwrap();
    assert_eq!(ab.bare_passed, 0);
    assert_eq!(ab.tsanga_passed, 1);
    assert!((ab.delta_pp - 100.0).abs() < 0.01);
    let _ = fs::remove_dir_all(&dir);
}
