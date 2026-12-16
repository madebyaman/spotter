// Spotter extension service worker.
//
// Talks to spotterd through the native messaging host `dev.spotter.native`
// (`spotter-native-host install` registers it). The host pushes every snapshot; while working
// they list the sites to block. The worker reports the active tab back so the judge sees
// which site is in front, not just "Google Chrome".
import {
  badge,
  blockedDomainFor,
  blockedDomains,
  blockedPageFor,
  buildDnrRules,
  isReportableUrl,
} from "./lib/rules.js";

const HOST = "dev.spotter.native";
const TICK = "spotter-tick"; // reconnect, heartbeat, badge
const BLOCKED_PAGE = chrome.runtime.getURL("blocked.html");

// Stored in chrome.storage.local, for the popup and the blocked page:
//   snapshot:   the daemon's latest snapshot (null: no daemon)
//   receivedAt: when it arrived (local ms), to count down without clock skew
//   link:       {state: "connected" | "offline" | "no-host" | "connecting", message}

let port = null;
let nextId = 1;
const pending = new Map(); // id -> resolve
let current = { snapshot: null, receivedAt: 0, online: false };

// ---------- the host ----------

function connect() {
  if (port) return;
  setLink("connecting");
  try {
    port = chrome.runtime.connectNative(HOST);
  } catch (e) {
    port = null;
    setLink("no-host", String(e?.message ?? e));
    return;
  }
  port.onMessage.addListener(onHostMessage);
  port.onDisconnect.addListener(() => {
    const message = chrome.runtime.lastError?.message ?? "the host exited";
    port = null;
    for (const resolve of pending.values()) resolve({ ok: false, message });
    pending.clear();
    if (/not found|forbidden/i.test(message)) {
      // Not installed (or not allowed for this extension): nothing to enforce.
      setLink("no-host", message);
      update(null, false);
    } else {
      // The host died: keep the last rules in force and try again on the next tick.
      setLink("offline", message);
      setTimeout(connect, 2000);
    }
  });
}

function onHostMessage(msg) {
  switch (msg?.type) {
    case "state":
      setLink("connected");
      update(msg.snapshot, true);
      break;
    case "offline":
      // spotterd isn't running: no session, so nothing to block.
      setLink("offline", msg.message);
      update(null, false);
      break;
    case "reply": {
      const resolve = pending.get(msg.id);
      pending.delete(msg.id);
      resolve?.({ ok: !!msg.ok, message: msg.message });
      break;
    }
  }
}

/** Send `{request}` or `{open}` to the host; resolves with {ok, message}. */
function send(body) {
  connect();
  if (!port) return Promise.resolve({ ok: false, message: "Spotter's native host isn't installed" });
  const id = nextId++;
  return new Promise((resolve) => {
    pending.set(id, resolve);
    try {
      port.postMessage({ id, ...body });
    } catch (e) {
      pending.delete(id);
      resolve({ ok: false, message: String(e?.message ?? e) });
    }
  });
}

async function setLink(state, message = null) {
  await chrome.storage.local.set({ link: { state, message } });
}

// ---------- state, blocking ----------

let applying = Promise.resolve();

function update(snapshot, online) {
  const previous = current.snapshot;
  current = { snapshot, receivedAt: Date.now(), online };
  applying = applying
    .then(() => apply(snapshot))
    .catch((e) => console.warn("spotter: applying the snapshot failed", e));
  paintBadge();
  // Starting to work: tell Spotter what's in front straight away.
  if (snapshot?.phase === "working" && previous?.phase !== "working") reportActiveTab();
}

async function apply(snapshot) {
  await chrome.storage.local.set({ snapshot, receivedAt: current.receivedAt });
  const domains = blockedDomains(snapshot);
  const rules = buildDnrRules(domains, BLOCKED_PAGE);
  const existing = await chrome.declarativeNetRequest.getDynamicRules();
  const key = (r) => JSON.stringify([r.id, r.action, r.condition]);
  if (existing.map(key).join() !== rules.map(key).join()) {
    await chrome.declarativeNetRequest.updateDynamicRules({ removeRuleIds: existing.map((r) => r.id), addRules: rules });
  }
  if (!domains.length) return;
  // Rules only catch new loads: send already-open tabs on blocked sites away too.
  for (const tab of await chrome.tabs.query({})) {
    const url = tab.url || tab.pendingUrl;
    const domain = url && blockedDomainFor(url, domains);
    if (domain) chrome.tabs.update(tab.id, { url: blockedPageFor(BLOCKED_PAGE, domain, url) }).catch(() => {});
  }
}

function paintBadge() {
  const { text, color } = badge(current.snapshot, current.receivedAt, Date.now(), current.online);
  chrome.action.setBadgeText({ text });
  chrome.action.setBadgeBackgroundColor({ color });
  chrome.action.setBadgeTextColor?.({ color: "#ffffff" });
}

// ---------- reporting the active tab ----------

let lastReport = "";

async function reportActiveTab() {
  if (current.snapshot?.phase !== "working" || !port) return;
  let win;
  try {
    win = await chrome.windows.getLastFocused({ populate: true });
  } catch {
    return;
  }
  const tab = win?.tabs?.find((t) => t.active);
  if (!tab || tab.incognito || !isReportableUrl(tab.url)) return;
  const report = JSON.stringify([tab.url, tab.title ?? ""]);
  lastReport = report;
  await send({ request: { cmd: "browser_tab", url: tab.url, title: tab.title ?? "" } });
}

chrome.tabs.onActivated.addListener(() => reportActiveTab());
chrome.windows.onFocusChanged.addListener((id) => id !== chrome.windows.WINDOW_ID_NONE && reportActiveTab());

chrome.tabs.onUpdated.addListener((tabId, change, tab) => {
  // In-page navigations (history.pushState) onto a blocked site get past the network rules.
  if (change.url) {
    const domain = blockedDomainFor(change.url, blockedDomains(current.snapshot));
    if (domain) {
      chrome.tabs.update(tabId, { url: blockedPageFor(BLOCKED_PAGE, domain, change.url) }).catch(() => {});
      return;
    }
  }
  if (tab.active && ("url" in change || "title" in change)) {
    const report = JSON.stringify([tab.url, tab.title ?? ""]);
    if (report !== lastReport) reportActiveTab();
  }
});

// ---------- lifecycle ----------

chrome.alarms.onAlarm.addListener((alarm) => {
  if (alarm.name !== TICK) return;
  connect();
  paintBadge();
  reportActiveTab(); // heartbeat: Spotter forgets a tab after 90 s
});

// The badge counts down in minutes; repaint more often than the 30 s alarm while awake.
setInterval(paintBadge, 10_000);

function start() {
  chrome.alarms.create(TICK, { periodInMinutes: 0.5 });
  connect();
}

chrome.runtime.onInstalled.addListener(start);
chrome.runtime.onStartup.addListener(start);
start();

// From the popup and the blocked page.
chrome.runtime.onMessage.addListener((msg, _sender, sendResponse) => {
  if (msg?.type === "request") {
    send({ request: msg.request }).then(sendResponse);
    return true;
  }
  if (msg?.type === "open") {
    send({ open: msg.what ?? "window" }).then(sendResponse);
    return true;
  }
  if (msg?.type === "reconnect") {
    connect();
    sendResponse({ ok: true });
  }
});
