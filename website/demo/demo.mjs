// Boots Linux in the page (unkernel), starts the released VeloServe in it, and shows its website.
import { checkSupport, createKernel } from "./files/web.mjs";
import { createBrowser } from "./guest-http.mjs";
import * as panel from "./panel.mjs";
import { site, panelIndex, config, welcome, TOKEN } from "./site.mjs";

const $ = (id) => document.getElementById(id);
const FILES = "/demo/files/";

let vm, browser;
let withPanel = false;
let host = "localhost";
let www = "/srv/www";
let current = "/";

const info = await fetch(`${FILES}demo.json`, { cache: "no-cache" }).then((r) => r.json())
    .catch(() => ({ version: "", megabytes: 20 })); // then the start itself reports the problem
document.querySelector(".version").textContent = info.version;
document.querySelector(".megabytes").textContent = info.megabytes;
if (info.panelMegabytes && "serviceWorker" in navigator) {
    document.querySelector(".panel-megabytes").textContent = info.megabytes + info.panelMegabytes;
    $("go-panel").hidden = false;
}

const stage = (text, part) => {
    $("stage").textContent = text;
    if (part === undefined) $("bar").removeAttribute("value");
    else $("bar").value = part;
};

function fail(title, detail) {
    $("loading").hidden = $("choices").hidden = true;
    const box = $("problem");
    box.replaceChildren();
    const strong = document.createElement("strong");
    strong.textContent = title;
    const p = document.createElement("p");
    p.textContent = detail;
    const links = document.createElement("p");
    links.innerHTML = 'You can also try VeloServe in <a href="https://github.com/codespaces/new?hide_repo_select=true&ref=main&repo=veloserve/veloserve">GitHub Codespaces</a> or <a href="https://ona.com/#https://github.com/veloserve/veloserve">Ona</a>, or <a href="/#install">install it</a>.';
    box.append(strong, p, links);
    box.hidden = false;
}

async function download(url) {
    const res = await fetch(url, { cache: "no-cache" });
    if (!res.ok) throw new Error(`${url}: ${res.status}`);
    return new Uint8Array(await res.arrayBuffer());
}

// Unpacked here, because the guest needs seconds for it.
const unpack = async (url) => {
    const tar = new Blob([await download(url)]).stream().pipeThrough(new DecompressionStream("gzip"));
    return new Uint8Array(await new Response(tar).arrayBuffer());
};

/** Runs a shell command as root in the guest. */
async function run(command, input) {
    const r = await vm.exec("sh", ["-c", command], { user: "root", cwd: "/", ...(input === undefined ? {} : { input }) });
    if (r.exitCode !== 0) throw new Error(`${command.slice(0, 80)}: ${r.stderr || r.stdout}`);
    return r.stdout;
}

// All in one script, because starting a program in the guest is slow.
const writeFiles = (files) => run("sh -e", Object.entries(files)
    .map(([path, text]) => `cat > ${path} << 'END-OF-FILE'\n${text.replace(/\n$/, "")}\nEND-OF-FILE\n`).join(""));

/** Sends a request to a web server in the guest. */
async function request(port, path, { method = "GET", headers = {}, body, to = host } = {}) {
    const answer = await browser.request({ host: to, port, path, method, body, mode: "navigate", headers: Object.entries(headers) });
    return new Response([204, 205, 304].includes(answer.status) ? null : answer.body, answer);
}

async function answers(port, path) {
    for (let i = 0; ; i++) {
        try {
            return await (await request(port, path)).text();
        } catch (error) {
            if (i > 150) throw error;
            await new Promise((r) => setTimeout(r, 100));
        }
    }
}

function showHost(name) {
    host = name;
    $("origin").textContent = `http://${host}`;
}

async function startServer() {
    stage("Starting VeloServe…", 0.95);
    await run("mkdir -p /srv/www");
    await writeFiles({ ...siteFiles(), "/etc/veloserve/veloserve.toml": config });
    await run("setsid veloserve --config /etc/veloserve/veloserve.toml > /var/log/veloserve/veloserve.log 2>&1 < /dev/null &");
    await answers(80, "/health");
}

async function startPanel(archive) {
    stage("Starting VeloPanel…", 0.95);
    await run("mkdir -p /usr/local/bin /etc/systemd/system /var/lib/velopanel && tar -x -C /usr/local/bin && ln -s /usr/bin/veloserve /usr/local/bin/", archive);
    await writeFiles({ ...panel.programs, ...panel.files });
    await run(`hostname demo && chmod 755 ${Object.keys(panel.programs).join(" ")} && systemctl start velopanel`);
    await answers(7070, "/api/health");
    stage("Setting up a website…", 0.98);
    const session = await panel.setUp(browser);
    www = `${panel.HOME}/public_html`;
    showHost(panel.DOMAIN);
    await run(`rm -f ${www}/index.html`);
    await writeFiles(siteFiles());
    await run(`chown -R demo:demo ${www} && chmod 777 /srv/data`);
    await answers(80, "/health");
    await panel.showPanel($("panel"), browser, session);
}

const siteFiles = () => Object.fromEntries(Object.entries({ ...site, ...(withPanel && { "index.php": panelIndex }) }).map(([name, text]) => [`${www}/${name}`, text]));

async function boot() {
    const support = await checkSupport();
    if (!support.ok) {
        fail("Your browser cannot run this yet.", "It needs a current Chrome, Edge, Firefox or Safari.");
        return;
    }
    $("choices").hidden = true;
    $("loading").hidden = false;
    stage("Downloading…", 0);

    const archives = Promise.all([unpack("/demo/runtime.tar.gz"), unpack(`${FILES}veloserve.tar.gz`), withPanel && unpack(`${FILES}velopanel.tar.gz`)]);
    archives.catch(() => {}); // reported where it is awaited
    // As a blob, because unkernel reads parts of it and not every web server can send parts.
    const image = URL.createObjectURL(new Blob([await download(`${FILES}alpine.erofs`)]));
    vm = await createKernel({
        distro: image,
        memoryMiB: 512,
        memoryFallbackMiB: [384, 256],
        log: (m) => console.debug(m),
        onProgress: (p) => {
            if (p.stage === "download") stage("Downloading…", p.total ? Math.min(p.loaded / p.total, 1) * 0.8 : undefined);
            else if (p.stage === "start") stage("Starting Linux…", 0.85);
        },
    });
    browser = createBrowser(vm);
    const [runtime, server, panelArchive] = await archives;
    stage("Installing VeloServe and PHP…", 0.9);
    await run("tar -x -C /", runtime);
    await run("tar -x -C /usr/bin && mkdir -p /srv/data /etc/veloserve /var/log/veloserve", server);
    await (withPanel ? startPanel(panelArchive) : startServer());
    await writeFiles({ "/etc/motd": welcome(info.version, www, withPanel) });
    for (const button of document.querySelectorAll("[data-with]")) button.hidden = button.dataset.with !== (withPanel ? "panel" : "server");
    $("panel-pane").hidden = $("about-panel").hidden = !withPanel;

    $("start").hidden = true;
    $("demo").hidden = $("about").hidden = false;
    $("code").value = withPanel ? panelIndex : site["index.php"];
    await load("/");
    say(withPanel
        ? "<b>It runs.</b> You are signed in to VeloPanel as the admin of this server. Below it is the website it manages."
        : "<b>It runs.</b> VeloServe made this page with PHP and kept a copy. Load it again to see the difference.");
    await terminal();
}

const say = (html) => { $("result").innerHTML = html; };

// The website is shown in a sandboxed frame. This script in it reports clicks and forms back here.
const BRIDGE = `<script>
addEventListener("click", (e) => { const a = e.target.closest("a[href]"); if (a) { e.preventDefault(); parent.postMessage({ path: a.getAttribute("href") }, "*"); } });
addEventListener("submit", (e) => { e.preventDefault(); const f = e.target; parent.postMessage({ path: f.getAttribute("action") || "", body: f.method === "post" ? new URLSearchParams(new FormData(f)).toString() : null }, "*"); });
<\/script>`;

addEventListener("message", (event) => {
    if (event.source !== $("view").contentWindow || typeof event.data?.path !== "string") return;
    const body = typeof event.data.body === "string" ? event.data.body : undefined;
    load(event.data.path || current, body).catch(report);
});

function fact(name, value, className = "") {
    const span = document.createElement("span");
    const b = document.createElement("b");
    b.textContent = value;
    b.className = className;
    span.append(`${name} `, b);
    return span;
}

async function load(path, body) {
    const url = new URL(path, `http://${host}${current}`);
    if (url.host !== host) {
        if (!withPanel) return say("That link leaves the demo.");
        showHost(url.host); // a website the visitor created in the panel
    }
    current = url.pathname + url.search;
    $("path").value = current;
    const init = body === undefined ? {} : { method: "POST", headers: { "Content-Type": "application/x-www-form-urlencoded" }, body };
    const started = performance.now();
    const res = await request(80, current, init);
    const text = await res.text();
    const ms = performance.now() - started;
    const cache = res.headers.get("x-cache");
    $("facts").replaceChildren(
        fact("Status", res.status),
        fact("From cache", cache === "HIT" ? "yes" : "no", cache === "HIT" ? "hit" : ""),
        fact("Time", `${ms.toFixed(0)} ms`),
    );
    const html = (res.headers.get("content-type") ?? "").includes("text/html");
    $("view").srcdoc = html ? BRIDGE + text : `<pre style="white-space:pre-wrap;padding:16px">${text.replace(/[&<]/g, (c) => (c === "&" ? "&amp;" : "&lt;"))}</pre>`;
    return { status: res.status, cache, ms };
}

const api = (path, token) =>
    request(80, `/api/v1/${path}`, { method: "POST", headers: token ? { Authorization: `Bearer ${token}` } : {} });

const purge = async () => {
    const res = await api("cache/purge", TOKEN);
    await res.text();
    if (!res.ok) throw new Error(`purge: ${res.status}`);
};

const openInPanel = (page, text) => {
    $("panel").contentWindow.location.hash = page;
    $("panel-pane").scrollIntoView({ behavior: "smooth", block: "center" });
    say(text);
};

const tries = {
    files: () => openInPanel("/files", "<b>Open public_html, then index.php.</b> Change the text, save it, and load the page again below."),
    services: () => openInPanel("/services", "<b>Stop veloserve here, then load the page again:</b> the website is gone. Start it and the website is back."),
    limit: () => openInPanel("/accounts", "<b>This account has its own Linux user, folder and website.</b> You can suspend it, or delete it and create your own. Then upload an index.php under Files and type the address below, such as http://mine.test/."),
    async again() {
        const r = await load(current);
        say(r.cache === "HIT"
            ? `<b>From the cache in ${r.ms.toFixed(0)} ms.</b> PHP did not run, so the time on the page stays the same.`
            : `<b>PHP made this page in ${r.ms.toFixed(0)} ms.</b> ${current === "/" && !withPanel ? "Load it again to get the copy from the cache." : "This page is never stored in the cache."}`);
    },
    async purge() {
        await purge();
        const r = await load("/");
        say(`<b>The cache is empty, so PHP made the page again</b> in ${r.ms.toFixed(0)} ms. Look at the new time on the page.`);
    },
    async secret() {
        const real = (await run(`cat ${www}/.env`)).trim();
        const r = await load("/.env");
        const span = document.createElement("code");
        span.textContent = real;
        say(`<b>Refused with status ${r.status}.</b> The file is there and contains ${span.outerHTML}. VeloServe does not give hidden files to visitors.`);
    },
    async api() {
        const res = await api("cache/purge");
        await res.text();
        say(`<b>Refused with status ${res.status}.</b> Only someone with the token can empty the cache.`);
    },
    edit() {
        show("editor");
        $("code").focus();
        say("<b>Change the code</b> on the right, then choose “Save and load”.");
    },
};

const report = (error) => {
    console.error(error);
    say(withPanel
        ? "<b>The website does not answer.</b> If you stopped VeloServe, start it again under Services in VeloPanel."
        : "<b>That did not work.</b> If you stopped VeloServe in the terminal, reload this page to start over.");
};

document.querySelectorAll("[data-try]").forEach((button) =>
    button.addEventListener("click", async () => {
        button.disabled = true;
        try { await tries[button.dataset.try](); } catch (error) { report(error); }
        button.disabled = false;
    }));
$("address").addEventListener("submit", (event) => {
    event.preventDefault();
    load($("path").value).catch(report);
});
$("save").addEventListener("click", async () => {
    try {
        await run(`cat > ${www}/index.php`, $("code").value);
        if (!withPanel) await purge();
        await load("/");
        say(withPanel ? "<b>Saved.</b> The website shows your change." : "<b>Saved.</b> The cache was emptied too, so you see your change at once.");
    } catch (error) { report(error); }
});

let term, fit;
function show(name) {
    for (const tab of ["terminal", "editor"]) {
        $(tab).hidden = tab !== name;
        $(`tab-${tab}`).setAttribute("aria-selected", String(tab === name));
    }
    if (name === "terminal") fit?.fit();
}
$("tab-terminal").addEventListener("click", () => show("terminal"));
$("tab-editor").addEventListener("click", async () => {
    show("editor");
    $("code").value = await run(`cat ${www}/index.php`).catch(() => $("code").value);
});

async function terminal() {
    term = new window.Terminal({ fontFamily: '"JetBrains Mono", monospace', fontSize: 13, theme: { background: "#111113" }, screenReaderMode: true });
    fit = new window.FitAddon.FitAddon();
    term.loadAddon(fit);
    term.open($("terminal"));
    fit.fit();
    const shell = await vm.spawn("sh", ["-c", "cat /etc/motd; exec sh"], {
        user: "root", cwd: www, cols: term.cols, rows: term.rows,
        env: { PS1: "demo:\\w# ", VELOSERVE_API_TOKEN: TOKEN },
    });
    term.onData((data) => shell.write(data));
    term.onResize(({ cols, rows }) => shell.resize(cols, rows));
    new ResizeObserver(() => { if (!$("terminal").hidden) fit.fit(); }).observe($("terminal"));
    shell.output.pipeTo(new WritableStream({ write: (bytes) => new Promise((done) => term.write(bytes, done)) })).catch(() => {});
    shell.ended.then(() => term.write("\r\nThe shell has ended. Reload the page to start over.\r\n"));
}

for (const button of [$("go"), $("go-panel")]) button.addEventListener("click", () => {
    withPanel = button === $("go-panel");
    $("go").disabled = $("go-panel").disabled = true;
    boot().catch((error) => {
        console.error(error);
        fail("The demo could not start.", `${error.message}. Reload the page to try again.`);
    });
});
