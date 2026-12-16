// Run: node --test extension/test/
import test from "node:test";
import assert from "node:assert/strict";
import {
  badge, blockedDomainFor, blockedDomains, blockedPageFor, buildDnrRules, clock, hostMatches,
  isReportableUrl, normalizeDomain, timer,
} from "../lib/rules.js";

const NOW = Date.parse("2026-12-16T10:00:00Z");
const PAGE = "chrome-extension://abc/blocked.html";

function snap(phase, { block, remaining = 600, paused = false, kind = "work" } = {}) {
  return {
    protocol: 1,
    now: new Date(NOW).toISOString(),
    phase,
    session: {
      cycle: 2, planned_cycles: 6,
      timer: phase === "working" || phase === "break"
        ? { kind, paused, remaining_secs: remaining, ends_at: new Date(NOW + remaining * 1000).toISOString() }
        : null,
    },
    ...(block ? { browser: { block, target: "ship it" } } : {}),
  };
}

test("normalizeDomain", () => {
  assert.equal(normalizeDomain("YouTube.com"), "youtube.com");
  assert.equal(normalizeDomain("https://www.reddit.com/r/x"), "www.reddit.com");
  assert.equal(normalizeDomain("*.x.com."), "x.com");
  assert.equal(normalizeDomain("not a domain"), "");
  assert.equal(normalizeDomain(7), "");
});

test("hostMatches covers subdomains, not lookalikes", () => {
  assert.ok(hostMatches("m.youtube.com", "youtube.com"));
  assert.ok(hostMatches("youtube.com", "youtube.com"));
  assert.ok(!hostMatches("notyoutube.com", "youtube.com"));
  assert.ok(!hostMatches("youtube.com.evil.io", "youtube.com"));
});

test("blocks only what the snapshot lists", () => {
  assert.deepEqual(blockedDomains(snap("break")), []);
  assert.deepEqual(blockedDomains(null), []);
  const domains = blockedDomains(snap("working", { block: ["reddit.com", "YouTube.com", "reddit.com"] }));
  assert.deepEqual(domains, ["reddit.com", "youtube.com"]);
  assert.equal(blockedDomainFor("https://old.reddit.com/r/rust", domains), "reddit.com");
  assert.equal(blockedDomainFor("https://www.youtube.com/watch?v=1", domains), "youtube.com");
  assert.equal(blockedDomainFor("https://docs.rs/", domains), null);
  assert.equal(blockedDomainFor("chrome://newtab", domains), null);
  assert.equal(blockedDomainFor("garbage", domains), null);
});

test("DNR rules redirect top-level loads to the blocked page", () => {
  const rules = buildDnrRules(["reddit.com", "youtube.com"], PAGE);
  assert.deepEqual(rules.map((r) => r.id), [1, 2]);
  assert.deepEqual(rules[0].condition, { regexFilter: "^https?://.*$", requestDomains: ["reddit.com"], resourceTypes: ["main_frame"] });
  assert.equal(rules[1].action.redirect.regexSubstitution, `${PAGE}?d=youtube.com#\\0`);
  assert.deepEqual(buildDnrRules([], PAGE), []);
  assert.equal(blockedPageFor(PAGE, "x.com", "https://x.com/a#b"), `${PAGE}?d=x.com#https://x.com/a#b`);
});

test("timer corrects for clock skew and pauses", () => {
  const s = snap("working", { remaining: 600 });
  // Our clock runs 30 s ahead of the daemon's; 10 s have passed since the snapshot arrived.
  const receivedAt = NOW + 30_000;
  assert.equal(timer(s, receivedAt, receivedAt + 10_000).remaining, 590);
  assert.equal(timer(snap("working", { remaining: 120, paused: true }), NOW, NOW + 60_000).remaining, 120);
  assert.equal(timer(snap("idle"), NOW, NOW), null);
});

test("clock and badge", () => {
  assert.equal(clock(0), "00:00");
  assert.equal(clock(754), "12:34");
  assert.equal(clock(-192), "+03:12");
  assert.equal(clock(3723), "1:02:03");

  assert.deepEqual(badge(snap("working", { remaining: 601 }), NOW, NOW).text, "11");
  assert.equal(badge(snap("working", { remaining: -200 }), NOW, NOW).text, "+3");
  assert.equal(badge(snap("working", { remaining: -200 }), NOW, NOW).color, "#ff9500");
  assert.equal(badge(snap("working", { paused: true }), NOW, NOW).text, "❚❚");
  assert.equal(badge(snap("break", { kind: "break" }), NOW, NOW).color, "#34c759");
  assert.equal(badge(snap("cycle_review"), NOW, NOW).text, "•");
  assert.equal(badge(snap("working"), NOW, NOW, false).text, "");
});

test("isReportableUrl", () => {
  assert.ok(isReportableUrl("https://docs.rs"));
  assert.ok(!isReportableUrl("chrome://extensions"));
  assert.ok(!isReportableUrl(undefined));
});
