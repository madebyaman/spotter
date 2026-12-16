import { blockedDomainFor, blockedDomains, clock, timer } from "./lib/rules.js";

const $ = (id) => document.getElementById(id);
const domain = new URLSearchParams(location.search).get("d") || "";
const original = location.hash.slice(1);
const canGoBack = /^https?:\/\//.test(original);

document.title = `${domain || "Blocked"} · Spotter`;
$("domain").textContent = domain || "This site";
if (canGoBack) $("orig").textContent = original;

$("close").addEventListener("click", async () => {
  const tab = await chrome.tabs.getCurrent();
  if (tab) chrome.tabs.remove(tab.id);
});
$("open").addEventListener("click", () => chrome.runtime.sendMessage({ type: "open", what: "window" }));
$("continue").addEventListener("click", () => location.replace(original));

let state = {};

function render() {
  const { snapshot, receivedAt = 0 } = state;
  const stillBlocked = !canGoBack || !!blockedDomainFor(original, blockedDomains(snapshot));
  const t = timer(snapshot, receivedAt);
  const s = snapshot?.session;

  $("continue").hidden = stillBlocked;
  $("tail").textContent = stillBlocked ? "is blocked while you work" : "is open again";
  $("sub").textContent = stillBlocked
    ? "It opens again on your break."
    : snapshot?.phase === "break" ? "You're on a break. Enjoy it." : "You're not in a work cycle.";
  $("clock").textContent = stillBlocked && t ? (t.paused ? "Paused" : clock(t.remaining)) : "";
  $("clock").classList.toggle("over", !!t && t.remaining < 0);
  $("cycle").textContent =
    stillBlocked && s?.cycle ? `${t && t.remaining < 0 ? "Overtime in cycle" : "left in cycle"} ${s.cycle}${s.planned_cycles ? ` of ${s.planned_cycles}` : ""}` : "";
  const target = stillBlocked ? snapshot?.browser?.target : null;
  $("targetBox").hidden = !target;
  $("target").textContent = target ?? "";
}

async function load() {
  state = await chrome.storage.local.get(["snapshot", "receivedAt"]);
  render();
}

chrome.storage.onChanged.addListener((changes, area) => area === "local" && changes.snapshot && load());
load();
setInterval(render, 1000);
