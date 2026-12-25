// Screenshot the web UI against the mock harness: real switchchat serve
// (:18090) + three mock engines (:18081-83). Token pre-seeded like webcheck.
//
// Deps live in a scratch cache, repo stays node_modules-free (the webcheck
// pattern): npm i playwright + npx playwright install webkit in
// ~/.cache/switchchat-shots, then:
//   NODE_PATH=~/.cache/switchchat-shots/node_modules node tools/shots/shot_web.js
const { webkit } = require("playwright");
const fs = require("fs");

(async () => {
  const browser = await webkit.launch();
  const ctx = await browser.newContext({
    viewport: { width: 1440, height: 900 },
    deviceScaleFactor: 2,
  });
  const page = await ctx.newPage();

  await page.goto("http://127.0.0.1:18090/");
  const tok = fs.readFileSync("/tmp/shot/token", "utf8").trim();
  await page.evaluate(
    (t) =>
      localStorage.setItem(
        "switchchat.settings",
        JSON.stringify({ theme: "dark", token: t }),
      ),
    tok,
  );
  await page.reload();
  await page.waitForSelector(".picker-btn");
  await page.waitForTimeout(900); // catalog tail

  // picker → the served model (title attr is the exact id)
  await page.click(".picker-btn");
  await page.waitForSelector(".pgroup .pmodel");
  await page.click('.pmodel[title="qwen3-32b"]');
  await page.waitForTimeout(250);
  if (await page.$(".picker-panel")) await page.click(".picker-btn"); // close

  await page.fill(
    "#input",
    "Why does speculative decoding speed things up without changing the output?",
  );
  await page.click("#send");
  await page.waitForSelector(".stats", { timeout: 20000 });
  await page.waitForTimeout(800); // settle

  const info = await page.evaluate(() => ({
    sessions: document.querySelectorAll(".session").length,
    sessionTitle: document
      .querySelector(".session")
      ?.textContent.trim()
      .slice(0, 60),
    picker: document.querySelector(".picker-btn")?.textContent.trim(),
    stats: document.querySelector(".stats")?.textContent.trim(),
    userMsg: document.querySelector(".msg .role, .role")?.textContent.trim(),
    assistantLen:
      document.querySelectorAll(".msg").length,
    thinkingOpen: !!document.querySelector(".thinking[open], details[open]"),
  }));
  console.log(JSON.stringify(info, null, 1));
  await page.screenshot({ path: "/tmp/shot/web.png" });
  await browser.close();
  console.log("shot: /tmp/shot/web.png");
})();