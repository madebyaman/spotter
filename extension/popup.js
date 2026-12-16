import { PHASES, blockedDomains, clock, timer } from "./lib/rules.js";

const $ = (id) => document.getElementById(id);
let state = {};
let shownActions = ""; // rebuild the buttons only when they change, not every second

function setActions(key, make) {
  if (key === shownActions) return;
  shownActions = key;
  $("actions").replaceChildren(...make());
}

function button(label, onClick, primary = false) {
  const b = document.createElement("button");
  b.textContent = label;
  if (primary) b.className = "primary";
  b.addEventListener("click", async () => {
    b.disabled = true;
    const res = await onClick().catch((e) => ({ ok: false, message: String(e) }));
    $("problem").textContent = res?.ok === false ? res.message ?? "That didn't work." : "";
    b.disabled = false;
  });
  return b;
}

const request = (cmd) => chrome.runtime.sendMessage({ type: "request", request: { cmd } });
const open = (what = "window") => chrome.runtime.sendMessage({ type: "open", what });

function render() {
  const { snapshot, receivedAt = 0, link } = state;
  const online = link?.state === "connected";
  $("dot").className = "dot " + (online ? "ok" : link?.state === "connecting" ? "" : "bad");
  $("dot").title = online ? "Connected to spotterd" : link?.message ?? "";

  if (!online || !snapshot) {
    $("phase").textContent = link?.state === "no-host" ? "Not set up" : "spotterd isn't running";
    $("cycle").textContent = "";
    $("clock").textContent = "";
    $("target").textContent = "";
    setActions("offline", () => [button("Try again", async () => chrome.runtime.sendMessage({ type: "reconnect" }))]);
    $("blocking").textContent = "";
    $("problem").innerHTML = "";
    const hint = document.createElement("span");
    hint.append(
      link?.state === "no-host"
        ? "Register the native host once:\n"
        : "Start it, e.g. ",
      Object.assign(document.createElement("code"), {
        textContent: link?.state === "no-host" ? "spotter-native-host install" : "systemctl --user start spotterd",
      }),
    );
    $("problem").append(hint);
    return;
  }

  const s = snapshot?.session;
  const t = timer(snapshot, receivedAt);
  $("phase").textContent = PHASES[snapshot.phase] ?? snapshot.phase;
  $("cycle").textContent = s && s.cycle > 0 ? `Cycle ${s.cycle}${s.planned_cycles ? ` of ${s.planned_cycles}` : ""}` : "";
  $("clock").textContent = t ? (t.paused ? "Paused" : clock(t.remaining)) : "";
  $("clock").className = "clock" + (t && t.remaining < 0 ? " over" : "");
  $("target").textContent = snapshot.browser?.target ?? "";

  const timed = snapshot.phase === "working" || snapshot.phase === "break";
  setActions(`${snapshot.phase}/${!!t?.paused}`, () => {
    const actions = [];
    if (timed) {
      actions.push(t?.paused ? button("Resume", () => request("resume"), true) : button("Pause", () => request("pause")));
      actions.push(button(snapshot.phase === "working" ? "Stop working" : "End break", () => request("next")));
    }
    // Prep, review and debrief are forms: they live in the window.
    actions.push(button(snapshot.phase === "idle" ? "Start a session…" : "Open Spotter", () => open(), !timed));
    return actions;
  });

  const blocked = blockedDomains(snapshot);
  $("blocking").textContent = blocked.length
    ? `Blocked while you work: ${blocked.join(", ")}`
    : snapshot.phase === "working" ? "Nothing blocked." : "Distracting sites are blocked while you work.";
}

async function load() {
  state = await chrome.storage.local.get(["snapshot", "receivedAt", "link"]);
  render();
}

chrome.storage.onChanged.addListener((_changes, area) => area === "local" && load());
chrome.runtime.sendMessage({ type: "reconnect" }).catch(() => {});
load();
setInterval(render, 1000);
