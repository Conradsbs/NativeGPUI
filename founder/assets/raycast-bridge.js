// cbx finder's bridge for Raycast extensions (cbx-finder-bridge v1).
//
// Raycast answers an extension's getSelectedFinderItems() by asking Apple's
// Finder, whatever file manager is in front. cbx finder puts this file at
// <extension>/node_modules/@raycast/api/index.js, where Node looks before
// Raycast's own copy of the API: it hands the extension that same API, with
// one function answering from cbx finder while cbx finder is the app in
// front. Nothing of Raycast's or of the extension's is changed; delete the
// file and the extension is as it was.
"use strict";

const fs = require("fs");
const os = require("os");
const path = require("path");

// Raycast's API as the extension would have found it without this file.
const real = require(require.resolve("@raycast/api", { paths: [path.resolve(__dirname, "..", "..", "..", "..")] }));

const CBX_FINDER = "com.conradbaulig.cbxfinder";
const STATE = path.join(os.homedir(), "Library", "Application Support", "Founder", "selection.json");

/** What cbx finder's window in use shows, while cbx finder runs. */
function shown() {
  try {
    const state = JSON.parse(fs.readFileSync(STATE, "utf8"));
    if (!state || typeof state.pid !== "number") return null;
    process.kill(state.pid, 0);
    return state;
  } catch {
    return null;
  }
}

async function getSelectedFinderItems() {
  const state = shown();
  if (state) {
    // cbx finder says so itself; Raycast's own answer covers a cbx finder
    // too old to say, and the moment Raycast's window takes the focus.
    let front = state.frontmost === true;
    if (!front) {
      try {
        front = (await real.getFrontmostApplication()).bundleId === CBX_FINDER;
      } catch {
        front = false;
      }
    }
    if (front) return (Array.isArray(state.selection) ? state.selection : []).map((item) => ({ path: item }));
  }
  return real.getSelectedFinderItems();
}

module.exports = new Proxy(real, {
  get(target, key) {
    return key === "getSelectedFinderItems" ? getSelectedFinderItems : Reflect.get(target, key);
  },
});
