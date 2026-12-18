#![cfg(feature = "anthropic")]

use lingua::processing::adapters::ProviderAdapter;
use lingua::providers::anthropic::AnthropicAdapter;
use lingua::serde_json::{Value, json};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

struct CountingAllocator;

static COUNTING: AtomicBool = AtomicBool::new(false);
static ALLOC_COUNT: AtomicUsize = AtomicUsize::new(0);
static ALLOC_BYTES: AtomicUsize = AtomicUsize::new(0);

#[global_allocator]
static GLOBAL: CountingAllocator = CountingAllocator;

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if COUNTING.load(Ordering::Relaxed) {
            ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
            ALLOC_BYTES.fetch_add(layout.size(), Ordering::Relaxed);
        }
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if COUNTING.load(Ordering::Relaxed) {
            ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
            ALLOC_BYTES.fetch_add(new_size, Ordering::Relaxed);
        }
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

fn measure_allocs<T>(f: impl FnOnce() -> T) -> (T, usize, usize) {
    ALLOC_COUNT.store(0, Ordering::SeqCst);
    ALLOC_BYTES.store(0, Ordering::SeqCst);
    COUNTING.store(true, Ordering::SeqCst);
    let result = f();
    COUNTING.store(false, Ordering::SeqCst);
    (
        result,
        ALLOC_COUNT.load(Ordering::SeqCst),
        ALLOC_BYTES.load(Ordering::SeqCst),
    )
}

#[test]
fn anthropic_request_detection_performs_zero_heap_allocations() {
    let adapter = AnthropicAdapter;

    let fifty_tools: Vec<Value> = (0..50)
        .map(|i| {
            json!({
                "name": format!("tool_{i}"),
                "description": format!("Description for tool {i}"),
                "input_schema": {
                    "type": "object",
                    "properties": {
                        "query": {"type": "string"},
                        "limit": {"type": "integer"}
                    },
                    "required": ["query"]
                },
                "cache_control": {"type": "ephemeral"}
            })
        })
        .collect();

    let fifty_tool_anthropic = json!({
        "model": "claude-sonnet-4-5-20250929",
        "max_tokens": 4096,
        "service_tier": "auto",
        "tool_choice": {"type": "tool", "name": "tool_0"},
        "messages": [{"role": "user", "content": "Hello"}],
        "tools": fifty_tools
    });

    let malformed_anthropic = json!({
        "model": "claude-sonnet-4-5-20250929",
        "max_tokens": 4096,
        "service_tier": "unknown_future_tier",
        "tool_choice": {"type": 123},
        "messages": [{"role": "user", "content": null}],
        "tools": [
            {"name": "tool_0", "input_schema": {"type": "object"}},
            "trailing_non_object"
        ]
    });

    let openai_trailing_non_object = json!({
        "model": "gpt-4o",
        "max_tokens": 1024,
        "tool_choice": {"type": "function", "function": {"name": "get_weather"}},
        "messages": [{"role": "user", "content": "Hello"}],
        "tools": [
            {"type": "function", "function": {"name": "get_weather"}},
            "trailing_non_object"
        ]
    });

    for (label, payload, expected) in [
        ("50-tool Anthropic payload", &fifty_tool_anthropic, true),
        (
            "malformed Anthropic passthrough",
            &malformed_anthropic,
            true,
        ),
        (
            "OpenAI payload with trailing non-object tool",
            &openai_trailing_non_object,
            false,
        ),
    ] {
        let (detected, allocs, bytes) = measure_allocs(|| adapter.detect_request(payload));
        assert_eq!(detected, expected, "wrong detection result for {label}");
        assert_eq!(
            (allocs, bytes),
            (0, 0),
            "detect_request must perform 0 heap allocations for {label}"
        );
    }

    let fixture_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../braintrust-llm-router/tests/fixtures/pi-seeded-anthropic.json");
    if fixture_path.exists() {
        let fixture_bytes = std::fs::read(&fixture_path).expect("read pi-seeded-anthropic.json");
        let fixture_payload: Value =
            lingua::serde_json::from_slice(&fixture_bytes).expect("parse pi-seeded-anthropic.json");
        let (detected, allocs, bytes) = measure_allocs(|| adapter.detect_request(&fixture_payload));
        assert!(
            detected,
            "pi-seeded-anthropic.json must detect as Anthropic"
        );
        assert_eq!(
            (allocs, bytes),
            (0, 0),
            "detect_request must perform 0 heap allocations for pi-seeded-anthropic.json"
        );
    }
}
