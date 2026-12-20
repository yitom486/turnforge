#![cfg(feature = "native")]
use turnforge::{
    UsageScope,
    native::codex::Tokens,
    runtime::{Usage, UsageSnapshot},
    tracked::measurements,
};

#[test]
fn last_call_is_neither_context_nor_an_additional_turn() {
    let mut usage = UsageSnapshot::default();
    usage.last_call = Some(Tokens {
        total_tokens: 8,
        input_tokens: 5,
        output_tokens: 3,
        reasoning_output_tokens: 2,
        cached_input_tokens: 4,
        cache_write_input_tokens: 0,
    });
    let rows: Vec<_> = measurements(&usage).collect();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, UsageScope::LastCall);
    let call = rows[0].1;
    assert_eq!(call.total_tokens, Some(8));
    assert_eq!(call.reasoning_tokens, Some(2));
    assert_eq!(call.cached_write_tokens, None);
    assert_eq!(call.context_used, None);

    usage.turn = Some(Usage::new(21, 12, 9).thought_tokens(5));
    usage.session = Some(Usage::new(72, 42, 30));
    usage.unscoped = Some(Usage::new(50, 30, 20));
    usage.context = Some((17, 256));
    let rows: Vec<_> = measurements(&usage).collect();
    assert_eq!(rows.len(), 4);
    let row = |scope| rows.iter().find(|(s, _)| *s == scope).unwrap().1;
    assert_eq!(row(UsageScope::Turn).total_tokens, Some(21));
    assert_eq!(row(UsageScope::Turn).reasoning_tokens, Some(5));
    assert_eq!(row(UsageScope::Session).context_used, Some(17));
    assert_eq!(row(UsageScope::Session).context_limit, Some(256));
    assert_eq!(row(UsageScope::Session).total_tokens, Some(72));
    assert_eq!(row(UsageScope::Snapshot).total_tokens, Some(50));
    assert_eq!(row(UsageScope::LastCall), call);
}
