//! A `blob:` address (also one nested thousands of times, RUSTSEC-2026-0592) is refused as a provider address, on a small stack.
use kb_core::insight_plan::check_base_url;

fn nested(depth: usize) -> String {
    format!("{}https://example.com/", "blob:".repeat(depth))
}

#[test]
fn blob_addresses_are_refused_without_overflowing_the_stack() {
    let refused = std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(|| {
            ["blob:https://example.com/".to_owned(), "blob:ws://example.com/".to_owned(), nested(2), nested(10_000)]
                .iter()
                .all(|u| check_base_url(u).is_some())
        })
        .unwrap()
        .join()
        .expect("no stack overflow");
    assert!(refused);
}
