# Spotter for Chrome

A Manifest V3 extension for Chrome (and Chromium, Brave, Edge, Vivaldi). Plain JS, no build step.

- **Blocks distracting sites while you work.** While a work cycle runs (paused too), every site
  in `[browser] block` (default `youtube.com`, `reddit.com`, subdomains included) opens a page with
  the time left and the cycle's target instead. Tabs already open on them are sent there too. On
  your break, or once the cycle ends, the page offers to continue to the site.
- **Tells Spotter which site is in front.** During work it reports the active tab (URL and title)
  when it changes, and every 30 s. With the AI judge on, a browser window in the judge's table then
  reads `Some video · youtube.com` instead of `google-chrome`. Incognito tabs are never reported.
- **Toolbar badge and popup**: minutes left (`+3` in overtime, `❚❚` paused, `•` when a form is
  waiting), pause/resume, stop working / end break, and a button that opens the Spotter window.

## How it connects

Browsers can't open spotterd's Unix socket, so the extension talks to `spotter-native-host` over
native messaging; the browser starts it on demand. It subscribes to spotterd and forwards each
snapshot, and passes the extension's requests on. Nothing listens on a TCP port. If spotterd isn't
running, nothing is blocked; if the host dies mid-cycle, the last rules stay until it's back.

## Install

```sh
cargo install --path crates/native-host
spotter-native-host install     # registers dev.spotter.native with every Chromium browser found
```

Then in `chrome://extensions`: turn on **Developer mode**, **Load unpacked**, pick this `extension/`
directory. The `key` in `manifest.json` pins the extension ID to
`gnhgfeaaifdcagafcmigonbejdmgcjio`, which is what the host allows. Re-run `install` if the host
binary moves; `spotter-native-host uninstall` removes the registrations.

The block list lives in Spotter's config (`~/.config/spotter/config.toml`), read again at each cycle:

```toml
[browser]
block = ["youtube.com", "reddit.com", "x.com"]
```

## Files

- `background.js`: service worker. Host connection, blocking (`declarativeNetRequest` redirects plus a
  sweep of open tabs and of in-page navigations), tab reports, badge.
- `lib/rules.js`: the pure parts (domain matching, rules, timer, badge), tested with
  `node --test extension/test/*.test.mjs`.
- `popup.*`, `blocked.*`, `page.css`: the popup and the page shown instead of a blocked site.
- `icons/spotter.svg`: the icon. The PNGs are rendered from it:
  `for s in 16 32 48 128; do magick -background none -density 384 icons/spotter.svg -resize ${s}x$s -strip icons/spotter-$s.png; done`

Debugging: the service worker's console is under *Details → Inspect views* on the extension card;
the host logs to the browser's stderr. If focus's extension is loaded too, both will block.
