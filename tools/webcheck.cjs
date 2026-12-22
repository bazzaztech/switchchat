// switchchat webcheck — UI regression check via jsdom (CJS; NODE_PATH points
// at the scratch jsdom install). Runs against a live `switchchat serve`:
//
//   node tools/webcheck.cjs [http://localhost:8083/]
//
// What it proves: the page loads, the CSS cascade agrees with the `hidden`
// attribute (the bug that shipped a permanent switch-popup: `#id { display:
// flex }` beats the UA `[hidden] { display: none }`), the gate opens and
// Cancel dismisses it for real, the drawer opens/closes, sessions render.
//
// Dev tool, not a product dependency: jsdom lives in ~/.cache, the repo
// stays node_modules-free. Paired with tools/webcheck.sh.

const { JSDOM } = require("jsdom");

const URL = process.argv[2] || "http://localhost:8083/";

async function main() {
  const dom = await JSDOM.fromURL(URL, {
    runScripts: "dangerously",
    resources: "usable",
    pretendToBeVisual: true,
    beforeParse(window) {
      // The page may prompt for the token on a 401; confirm for deletes.
      window.prompt = () => "";
      window.confirm = () => true;
      // jsdom's crypto may lack randomUUID depending on version.
      if (window.crypto && !window.crypto.randomUUID) {
        window.crypto.randomUUID = () =>
          "test-" + Math.random().toString(36).slice(2);
      }
    },
  });

  // Wait for load + the async catalog tail (fetch fails or 401s; both fine).
  await new Promise((resolve) => {
    if (dom.window.document.readyState === "complete") return resolve();
    dom.window.addEventListener("load", resolve);
  });
  await new Promise((r) => setTimeout(r, 600));

  const w = dom.window;
  const d = w.document;
  const cs = (id) => w.getComputedStyle(d.getElementById(id)).display;

  const checks = [];
  const check = (name, pass, detail) =>
    checks.push({ name, pass: !!pass, detail: detail || "" });

  // 1. The [hidden]-vs-display bug: hidden elements must compute to none.
  check("gate overlay hidden on load", cs("gate-overlay") === "none", cs("gate-overlay"));
  check("drawer hidden on load", cs("drawer") === "none", cs("drawer"));
  check("switch-status hidden on load", cs("switch-status") === "none", cs("switch-status"));

  // 2. The gate opens — and Cancel dismisses it *for real* (computed style,
  //    not just the attribute).
  w.eval(
    `gatePending = { engine: "SPLASH", model: "Muse-Glimmer", key: "muse", down: false }; openGate();`,
  );
  check("gate shows when opened", cs("gate-overlay") === "flex", cs("gate-overlay"));
  check(
    "gate title names the engine",
    d.getElementById("gate-title").textContent.includes("SPLASH"),
    d.getElementById("gate-title").textContent,
  );
  d.getElementById("gate-cancel").click();
  check("cancel dismisses the gate", cs("gate-overlay") === "none", cs("gate-overlay"));

  // 3. Down-engine wording ("Start SPLASH with X?").
  w.eval(
    `gatePending = { engine: "SPLASH", model: "Inkling", key: "inkling", down: true }; openGate();`,
  );
  check(
    "down-engine wording",
    d.getElementById("gate-title").textContent.startsWith("Start SPLASH"),
    d.getElementById("gate-title").textContent,
  );
  d.getElementById("gate-cancel").click();

  // 4. Drawer opens and closes.
  d.getElementById("gear").click();
  check("drawer opens", cs("drawer") === "flex", cs("drawer"));
  check("drawer fields load", d.getElementById("set-token") !== null);
  d.getElementById("drawer-close").click();
  check("drawer closes", cs("drawer") === "none", cs("drawer"));

  // 5. Sessions still work (regression floor).
  w.eval(`newSession()`);
  check("session renders in the sidebar", d.querySelectorAll(".session").length === 1);
  check("composer present", d.getElementById("input") !== null);
  check("picker button present", d.querySelector(".picker-btn") !== null);

  // Report.
  let failed = 0;
  for (const c of checks) {
    if (!c.pass) failed++;
    console.log(
      `${c.pass ? "✓" : "✗"} ${c.name}${c.pass ? "" : `  [got: ${c.detail}]`}`,
    );
  }
  console.log(
    failed === 0
      ? `\nwebcheck: all ${checks.length} pass`
      : `\nwebcheck: ${failed}/${checks.length} FAILED`,
  );
  dom.window.close();
  process.exit(failed === 0 ? 0 : 1);
}

main().catch((e) => {
  console.error("webcheck crashed:", e);
  process.exit(2);
});