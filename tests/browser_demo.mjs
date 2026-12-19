// Runs veloserve.io/demo in a real browser. Needs scripts/browser-demo/fetch.sh first, and puppeteer-core.
//   node tests/browser_demo.mjs [chrome|firefox] [path of the browser] [website, default: the local files]
import { createReadStream, existsSync } from "node:fs";
import { createServer } from "node:http";
import { extname, join, normalize } from "node:path";
import { createRequire } from "node:module";

const require = createRequire(join(process.cwd(), "x.js"));
const puppeteer = require("puppeteer-core");
const [browserName = "chrome", executablePath = "/usr/bin/google-chrome", website] = process.argv.slice(2);
const root = new URL("../website", import.meta.url).pathname;
const types = { ".html": "text/html", ".mjs": "text/javascript", ".js": "text/javascript", ".css": "text/css", ".json": "application/json", ".wasm": "application/wasm", ".svg": "image/svg+xml" };

const server = createServer((req, res) => {
    let file = join(root, normalize(new URL(req.url, "http://x").pathname));
    if (existsSync(join(file, "index.html"))) file = join(file, "index.html");
    if (!existsSync(file)) return res.writeHead(404).end();
    res.writeHead(200, { "Content-Type": types[extname(file)] ?? "application/octet-stream", "X-Content-Type-Options": "nosniff", "X-Frame-Options": "DENY" });
    createReadStream(file).pipe(res);
});
await new Promise((done) => server.listen(0, "127.0.0.1", done));
const url = `${website ?? `http://127.0.0.1:${server.address().port}`}/demo`;

const browser = await puppeteer.launch({ browser: browserName, executablePath, headless: true, args: browserName === "chrome" ? ["--no-sandbox"] : [] });
let failed = false;
const check = (name, good, detail = "") => {
    console.log(`${good ? "ok  " : "FAIL"} ${name}${good ? "" : `: ${detail}`}`);
    failed ||= !good;
};
const wait = (page, condition, ...args) => page.waitForFunction(condition, { timeout: 60000 }, ...args);
const watch = (page) => {
    const errors = [];
    page.on("pageerror", (e) => errors.push(e.message));
    page.on("console", (m) => m.type() === "error" && errors.push(m.text()));
    return errors;
};

async function demo() {
    const page = await browser.newPage();
    await page.setViewport({ width: 1300, height: 900 });
    const errors = watch(page);
    const result = () => page.$eval("#result", (e) => e.textContent);
    const site = async (text) => {
        for (let i = 0; i < 50; i++) {
            const frame = await (await page.$("#view")).contentFrame();
            const found = await frame.evaluate(() => document.body?.innerText ?? "").catch(() => "");
            if (found.includes(text)) return { frame, found };
            await new Promise((r) => setTimeout(r, 200));
        }
        throw new Error(`the website does not show "${text}"`);
    };
    const choose = async (name, expected) => {
        await page.click(`[data-try=${name}]`);
        await wait(page, (t) => document.getElementById("result").textContent.includes(t), expected);
        return result();
    };
    const time = (text) => text.match(/\d\d:\d\d:\d\d\.\d{3}/)?.[0];

    await page.goto(url);
    await wait(page, () => /\d/.test(document.querySelector(".version").textContent));
    const version = await page.$eval(".version", (e) => e.textContent);
    const started = Date.now();
    await page.click("#go");
    await wait(page, () => !document.getElementById("demo").hidden || !document.getElementById("problem").hidden);
    if (await page.$eval("#demo", (e) => e.hidden)) throw new Error(await page.$eval("#problem", (e) => e.textContent));
    console.log(`VeloServe ${version} started after ${((Date.now() - started) / 1000).toFixed(1)} s`);

    const first = await site("Hello from VeloServe");
    check("PHP makes the page", /PHP 8\.\d+\.\d+ made/.test(first.found) && time(first.found), first.found);
    await choose("again", "From the cache");
    check("the second request comes from the cache", time((await site("Hello from")).found) === time(first.found));
    await choose("purge", "The cache is empty");
    check("purging makes PHP run again", time((await site("Hello from")).found) !== time(first.found));
    check("hidden files are refused", (await choose("secret", "Refused with status")).includes("404"), await result());
    check("the API needs the token", (await choose("api", "Only someone")).includes("401"), await result());

    await page.$eval("#path", (e) => { e.value = "/guestbook.php"; });
    await page.click("#address button");
    const { frame } = await site("Guestbook");
    await frame.type("input[name=message]", "Hi <b>you</b>");
    await frame.click("button");
    await site("Hi <b>you</b>");
    check("forms work", true);

    await page.click("[data-try=edit]");
    await page.$eval("#code", (e) => { e.value = e.value.replace("'VeloServe'", "'my edit'"); });
    await page.click("#save");
    await site("Hello from my edit");
    check("edited PHP runs", true);

    await page.click("#tab-terminal");
    await page.click("#terminal");
    await page.keyboard.type("veloserve --version; echo $((6*7))\n");
    await wait(page, (v) => {
        const text = document.querySelector("#terminal .xterm-rows").textContent;
        return text.includes(`veloserve ${v}`) && text.includes("42");
    }, version);
    check("the terminal works", true);
    check("no errors on the page", errors.length === 0, errors.join("\n"));
    await page.close();
}

async function oldBrowser() {
    const page = await browser.newPage();
    await page.evaluateOnNewDocument(() => { delete WebAssembly.Suspending; delete WebAssembly.promising; });
    await page.goto(url);
    await wait(page, () => /\d/.test(document.querySelector(".version").textContent));
    await page.click("#go");
    await wait(page, () => !document.getElementById("problem").hidden);
    const text = await page.$eval("#problem", (e) => e.textContent);
    check("an old browser gets other ways to try it", text.includes("cannot run this yet") && text.includes("Codespaces"), text);
    await page.close();
}

try {
    await demo();
    await oldBrowser();
} catch (error) {
    check("the demo runs", false, error.message);
}
await browser.close();
server.close();
process.exit(failed ? 1 : 0);
