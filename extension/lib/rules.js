// Pure logic: no chrome.* APIs here, so it runs under `node --test`.

/** Lowercase host name from what the daemon sends; "" if it isn't one. */
export function normalizeDomain(d) {
  if (typeof d !== "string") return "";
  let s = d.trim().toLowerCase();
  s = s.replace(/^[a-z][a-z0-9+.-]*:\/\//, "");
  s = s.split(/[/?#]/)[0];
  s = s.replace(/:\d+$/, "");
  s = s.replace(/^\*\./, "").replace(/^\.+|\.+$/g, "");
  if (!/^[a-z0-9.-]+$/.test(s) || !s.includes(".")) return "";
  return s;
}

/** True when host is domain or a subdomain of it (not a lookalike). */
export function hostMatches(host, domain) {
  if (!host || !domain) return false;
  host = host.toLowerCase().replace(/\.$/, "");
  return host === domain || host.endsWith("." + domain);
}

/** The sites blocked right now, from a snapshot (`browser.block`, set only while working). */
export function blockedDomains(snapshot) {
  const list = snapshot?.browser?.block;
  if (!Array.isArray(list)) return [];
  return [...new Set(list.map(normalizeDomain).filter(Boolean))].sort();
}

/** The blocked site covering this URL, or null. */
export function blockedDomainFor(url, domains) {
  let host;
  try {
    const u = new URL(url);
    if (u.protocol !== "http:" && u.protocol !== "https:") return null;
    host = u.hostname;
  } catch {
    return null;
  }
  return domains.filter((d) => hostMatches(host, d)).sort((a, b) => b.length - a.length)[0] ?? null;
}

/** The page shown instead of a blocked one; the original URL rides in the fragment. */
export function blockedPageFor(blockedPage, domain, url) {
  return `${blockedPage}?d=${encodeURIComponent(domain)}#${url}`;
}

/** declarativeNetRequest rules: redirect top-level loads of each blocked site (and its subdomains). */
export function buildDnrRules(domains, blockedPage) {
  return domains.map((domain, i) => ({
    id: i + 1,
    priority: 1,
    action: {
      type: "redirect",
      redirect: { regexSubstitution: `${blockedPage}?d=${encodeURIComponent(domain)}#\\0` },
    },
    condition: { regexFilter: "^https?://.*$", requestDomains: [domain], resourceTypes: ["main_frame"] },
  }));
}

/** Pages worth telling Spotter about. */
export function isReportableUrl(url) {
  return typeof url === "string" && /^https?:/i.test(url);
}

/**
 * The timer as of `nowMs`: seconds left (negative in overtime), its kind and whether it's paused.
 * `receivedAt` (local ms) and `snapshot.now` (daemon clock) correct for clock skew.
 */
export function timer(snapshot, receivedAt, nowMs = Date.now()) {
  const t = snapshot?.session?.timer;
  if (!t) return null;
  const skew = Date.parse(snapshot.now) - receivedAt;
  const remaining = t.paused
    ? t.remaining_secs
    : Math.round((Date.parse(t.ends_at) - (nowMs + skew)) / 1000);
  return { kind: t.kind, paused: t.paused, remaining };
}

/** 12:05, or +03:12 in overtime. */
export function clock(secs) {
  const over = secs < 0;
  const s = Math.abs(secs);
  const h = Math.floor(s / 3600), m = Math.floor((s % 3600) / 60), sec = s % 60;
  const mm = h ? `${h}:${String(m).padStart(2, "0")}` : String(m).padStart(2, "0");
  return `${over ? "+" : ""}${mm}:${String(sec).padStart(2, "0")}`;
}

export const PHASES = {
  idle: "No session",
  session_prep: "Session prep",
  cycle_prep: "Cycle prep",
  working: "Working",
  cycle_review: "Cycle review",
  break: "Break",
  session_debrief: "Debrief",
};

/** The toolbar badge: minutes left while working or on break, a mark when a form is waiting. */
export function badge(snapshot, receivedAt, nowMs = Date.now(), online = true) {
  if (!online || !snapshot) return { text: "", color: "#8e8e93" };
  const t = timer(snapshot, receivedAt, nowMs);
  switch (snapshot.phase) {
    case "working":
    case "break": {
      const color = snapshot.phase === "break" ? "#34c759" : t && t.remaining < 0 ? "#ff9500" : "#0a84ff";
      if (!t) return { text: "", color };
      if (t.paused) return { text: "❚❚", color: "#8e8e93" };
      const mins = Math.ceil(Math.abs(t.remaining) / 60);
      return { text: t.remaining < 0 ? `+${Math.floor(-t.remaining / 60)}` : `${mins}`, color };
    }
    case "session_prep":
    case "cycle_prep":
    case "cycle_review":
    case "session_debrief":
      return { text: "•", color: "#ff9500" };
    default:
      return { text: "", color: "#8e8e93" };
  }
}
