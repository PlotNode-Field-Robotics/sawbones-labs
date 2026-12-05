//! The per-principal bucket budget of `render` (design 7.3, #418) on the
//! simulated bench: spend to the edge, the refusal and its code, no charge
//! and no latch report on a refusal, the refill after the rolling hour (the
//! simulated clock), and who shares a budget. Every number is counted from
//! the bench's own answers, and the clock moves only when a call or the test
//! moves it, so the runs are deterministic.

use serde_json::{json, Value};

use sawbones_mcp::store::Store;
use sawbones_mcp::{Backend, Latch, ToolResult};
use sawbones_mvp_host::budget::{BUCKET_BUDGET_PER_SOURCE_PER_HOUR as LIMIT, BUDGET_WINDOW_NS};
use sawbones_mvp_host::latch::HostLatch;
use sawbones_mvp_host::sim::SimWorld;
use sawbones_mvp_host::tools::Snapshot;
use sawbones_mvp_host::Bench;
use sawbones_reading::UtcNanos;

/// An instrument with one channel in the simulated bench: a one-reading
/// histogram of it is one bucketed value.
const ONE_CHANNEL: &str = "meter";

fn bench() -> Bench {
    Bench::sim_seeded(SimWorld::new().unwrap(), UtcNanos::from_unix_nanos(5)).unwrap()
}

fn handle_of(r: &ToolResult) -> String {
    let rest = r.text.split("handle ").nth(1).expect("a handle");
    rest.split(' ').next().unwrap().to_owned()
}

fn args(handle: &str) -> Value {
    json!({ "from_handles": [handle], "kind": "histogram" })
}

/// What the `budget:` legend line says is left, lowest first.
fn left(r: &ToolResult) -> Vec<(String, u64)> {
    let line = r
        .text
        .lines()
        .find(|l| l.starts_with("budget: "))
        .unwrap_or_else(|| panic!("no budget line: {}", r.text));
    let list = line.split("lowest first: ").nth(1).unwrap();
    list.split(", ")
        .map(|p| {
            let (src, n) = p.rsplit_once(' ').unwrap();
            (src.to_owned(), n.parse().unwrap())
        })
        .collect()
}

/// Draws until a refusal, up to a bound; returns the drawn count and the
/// refusal.
fn spend(b: &mut Bench, handle: &str) -> (u64, ToolResult) {
    for drawn in 0..=LIMIT {
        let r = b.call_tool_result("render", args(handle));
        if r.is_error {
            return (drawn, r);
        }
    }
    panic!("never refused");
}

fn one_handle(b: &mut Bench) -> String {
    handle_of(&b.call_tool_result("read", json!({ "instrument": ONE_CHANNEL })))
}

#[test]
fn spending_to_the_edge_works_and_one_more_is_refused_with_the_code() {
    let mut b = bench();
    let h = one_handle(&mut b);
    let first = b.call_tool_result("render", args(&h));
    assert!(!first.is_error, "{}", first.text);
    let per_call = LIMIT - left(&first)[0].1;
    assert!(per_call >= 1);
    let (more, refused) = spend(&mut b, &h);
    assert_eq!(more + 1, LIMIT / per_call);
    assert!(refused.is_error);
    assert!(
        refused.text.starts_with("render: bucket_budget_spent: "),
        "{}",
        refused.text
    );
    assert!(refused.structured.is_none());
    for way in ["session_query", "look", "never budgeted"] {
        assert!(refused.text.contains(way), "{way}: {}", refused.text);
    }
    // The refill time is an RFC 3339 UTC instant in the future of the host.
    let at = refused.text.split("back at ").nth(1).unwrap();
    assert!(at.starts_with("20") && at.contains("T"), "{at}");
    // orient shows the lowest source's remainder, in both halves.
    let o = b.call_tool_result("orient", json!({}));
    let rest = LIMIT % per_call;
    assert!(
        o.text.contains(&format!("lowest: {ONE_CHANNEL}/"))
            && o.text.contains(&format!(" {rest} of {LIMIT}")),
        "{}",
        o.text
    );
    let lowest = &o.structured.as_ref().unwrap()["saw"]["budget"]["lowest"];
    assert_eq!(lowest["left"], rest);
    assert_eq!(
        lowest["source"].as_str().unwrap().split('/').next(),
        Some(ONE_CHANNEL)
    );
}

#[test]
fn a_refusal_charges_nothing_and_leaves_the_latch_line_alone() {
    let mut b = bench();
    let h = one_handle(&mut b);
    let (_, first_refusal) = spend(&mut b, &h);
    let line = b.latch().latch_line();
    let o = b.call_tool_result("orient", json!({}));
    let before = o.structured.unwrap()["saw"]["budget"].clone();
    for _ in 0..3 {
        let again = b.call_tool_result("render", args(&h));
        assert!(again.is_error);
        assert!(again.text.contains("bucket_budget_spent"));
    }
    assert_eq!(b.latch().latch_line(), line);
    let o = b.call_tool_result("orient", json!({}));
    assert_eq!(o.structured.unwrap()["saw"]["budget"], before);
    assert!(first_refusal.text.contains("nothing was charged"));
}

#[test]
fn the_budget_refills_when_the_hour_passes_on_the_sim_clock() {
    let mut b = bench();
    let h = one_handle(&mut b);
    let first = b.call_tool_result("render", args(&h));
    let per_call = LIMIT - left(&first)[0].1;
    let (_, refused) = spend(&mut b, &h);
    assert!(refused.is_error);
    // Less than an hour after the first charge (each call moved the clock a
    // poll period, 512 s at most in all): still refused.
    let clock = b.world().unwrap().clock();
    clock.advance_nanos(BUDGET_WINDOW_NS / 2);
    assert!(b.call_tool_result("render", args(&h)).is_error);
    // More than an hour after every charge: the whole budget is back.
    clock.advance_nanos(BUDGET_WINDOW_NS);
    let r = b.call_tool_result("render", args(&h));
    assert!(!r.is_error, "{}", r.text);
    assert_eq!(left(&r)[0].1, LIMIT - per_call);
}

fn ask(
    b: &mut Bench,
    who: &str,
    latch: &mut HostLatch,
    store: &mut Store<Snapshot>,
    name: &str,
    arguments: Value,
) -> ToolResult {
    b.call_tool_result_as(who, latch, store, name, arguments)
}

#[test]
fn two_connections_of_one_principal_share_a_budget_and_two_principals_do_not() {
    let mut b = bench();
    let (mut la, mut sa) = (HostLatch::new(), Store::default());
    let (mut lb, mut sb) = (HostLatch::new(), Store::default());
    let (mut lc, mut sc) = (HostLatch::new(), Store::default());
    let read = json!({ "instrument": ONE_CHANNEL });
    let ha = handle_of(&ask(
        &mut b,
        "alice",
        &mut la,
        &mut sa,
        "read",
        read.clone(),
    ));
    let hb = handle_of(&ask(
        &mut b,
        "alice",
        &mut lb,
        &mut sb,
        "read",
        read.clone(),
    ));
    let hc = handle_of(&ask(&mut b, "bob", &mut lc, &mut sc, "read", read));
    let one = ask(&mut b, "alice", &mut la, &mut sa, "render", args(&ha));
    assert!(!one.is_error, "{}", one.text);
    let per_call = LIMIT - left(&one)[0].1;
    // Connection A spends alice's budget to the edge.
    let mut calls = 1;
    loop {
        let r = ask(&mut b, "alice", &mut la, &mut sa, "render", args(&ha));
        if r.is_error {
            assert!(r.text.contains("bucket_budget_spent"), "{}", r.text);
            break;
        }
        calls += 1;
        assert!(calls <= LIMIT, "never refused");
    }
    assert_eq!(calls, LIMIT / per_call);
    // Connection B of alice finds it spent; bob has all of his.
    let r = ask(&mut b, "alice", &mut lb, &mut sb, "render", args(&hb));
    assert!(
        r.is_error && r.text.contains("bucket_budget_spent"),
        "{}",
        r.text
    );
    // Bob's handle was read last, so its snapshot holds more history and
    // his histogram may have more bins than alice's first one: he is
    // charged his own bin count, from his full budget.
    let r = ask(&mut b, "bob", &mut lc, &mut sc, "render", args(&hc));
    assert!(!r.is_error, "{}", r.text);
    assert_eq!(left(&r)[0].1, LIMIT - bins_of(&r));
}

/// The bin count a histogram reply states ("N bin(s)").
fn bins_of(r: &ToolResult) -> u64 {
    r.text
        .split(" bin(s)")
        .find_map(|before| before.rsplit(' ').next()?.parse().ok())
        .unwrap_or_else(|| panic!("no bin count: {}", r.text))
}
