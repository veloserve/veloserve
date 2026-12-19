// Service worker for VeloPanel in the demo. The panel's page runs in a frame at /demo/panel/, and
// everything it asks for goes to the demo page that owns the frame, which passes it to the guest.
const SCOPE = "/demo/panel/";

self.addEventListener("install", () => self.skipWaiting());
self.addEventListener("activate", (event) => event.waitUntil(self.clients.claim()));
self.addEventListener("fetch", (event) => {
    const url = new URL(event.request.url);
    if (url.origin === self.location.origin) event.respondWith(forward(event, url));
});

async function forward({ request, clientId }, url) {
    // Several demos can be open. The frame's address names the one it belongs to.
    const frame = request.mode === "navigate" ? url : new URL((await self.clients.get(clientId))?.url ?? url);
    const tab = frame.searchParams.get("tab");
    const path = url.pathname.startsWith(SCOPE) ? `/${url.pathname.slice(SCOPE.length)}` : url.pathname + url.search;
    const body = ["GET", "HEAD"].includes(request.method) ? null : await request.arrayBuffer();

    const id = crypto.randomUUID();
    const channel = new BroadcastChannel(`veloserve-demo-${tab}`);
    const answer = await new Promise((resolve) => {
        channel.onmessage = ({ data }) => data.answerTo === id && resolve(data);
        setTimeout(() => resolve({ error: "The demo does not answer. Reload the page to start over." }), 60000);
        channel.postMessage({ id, request: { method: request.method, path, mode: request.mode, headers: [...request.headers], body } });
    });
    channel.close();
    if (answer.error) return new Response(answer.error, { status: 502, headers: { "Content-Type": "text/plain; charset=utf-8" } });

    // The panel refuses to be shown in a frame. Only that is lifted here.
    const headers = answer.headers.filter(([name]) => name !== "x-frame-options").map(([name, value]) =>
        [name, name === "content-security-policy" ? value.replace(/frame-ancestors[^;]*(;|$)/i, "") : value]);
    const empty = [204, 205, 304].includes(answer.status);
    return new Response(empty ? null : answer.body, { status: answer.status, headers });
}
