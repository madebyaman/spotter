// Run: node --test extension/test/
import test from "node:test";
import assert from "node:assert/strict";
import { blockedDomainFor, blockedDomains, hostMatches } from "../lib/rules.js";

const snap = (phase, block) => ({ phase, ...(block ? { browser: { block, target: "ship it" } } : {}) });

test("hostMatches covers subdomains, not lookalikes", () => {
  assert.ok(hostMatches("m.youtube.com", "youtube.com"));
  assert.ok(!hostMatches("notyoutube.com", "youtube.com"));
  assert.ok(!hostMatches("youtube.com.evil.io", "youtube.com"));
});

test("blocks only what the snapshot lists", () => {
  assert.deepEqual(blockedDomains(snap("break")), []);
  const domains = blockedDomains(snap("working", ["reddit.com", "YouTube.com"]));
  assert.equal(blockedDomainFor("https://old.reddit.com/r/rust", domains), "reddit.com");
  assert.equal(blockedDomainFor("https://docs.rs/", domains), null);
});
