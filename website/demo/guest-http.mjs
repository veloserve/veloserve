// Requests to the web servers in the guest, as a browser would send them.
//
// vm.fetch() is built on the Fetch API, and a page may not set Origin,
// Sec-Fetch-* or Cookie there, nor read Set-Cookie. VeloPanel decides from
// those headers whether it is talking to a browser and keeps the session in a
// cookie, so this speaks HTTP over vm.connect() and keeps the cookies itself.
const HOP_HEADERS = /^(host|connection|content-length|transfer-encoding|accept-encoding|cookie|origin|sec-fetch-.*)$/i;

export function createBrowser(vm) {
  const jars = new Map(); // "host:port" -> Map(name -> value)

  async function request({ host, port, method = "GET", path = "/", headers = [], body, mode = "cors" }) {
    const site = `${host}:${port}`;
    const authority = port === 80 ? host : site;
    const jar = jars.get(site) ?? jars.set(site, new Map()).get(site);
    const bytes = typeof body === "string" ? new TextEncoder().encode(body) : new Uint8Array(body ?? 0);
    const sends = !["GET", "HEAD"].includes(method);

    const lines = [
      `${method} ${path} HTTP/1.1`, `Host: ${authority}`, "Connection: close", "Accept-Encoding: identity",
      "Sec-Fetch-Site: same-origin", `Sec-Fetch-Mode: ${mode}`,
      ...[...headers].filter(([k]) => !HOP_HEADERS.test(k)).map(([k, v]) => `${k}: ${v}`),
    ];
    if (sends) lines.push(`Origin: http://${authority}`, `Content-Length: ${bytes.length}`);
    if (jar.size) lines.push(`Cookie: ${[...jar].map(([k, v]) => `${k}=${v}`).join("; ")}`);

    const answer = parse(await exchange(vm, port, join([latin1Bytes(`${lines.join("\r\n")}\r\n\r\n`), bytes])), method);
    for (const [name, value] of answer.headers) if (name === "set-cookie") remember(jar, value);
    return answer;
  }

  return { request };
}

async function exchange(vm, port, message) {
  const socket = await vm.connect(port);
  try {
    const writer = socket.writable.getWriter();
    await writer.write(message);
    const chunks = [];
    for (const reader = socket.readable.getReader(); ;) {
      const { done, value } = await reader.read();
      if (done) return join(chunks);
      chunks.push(value);
    }
  } finally {
    socket.close().catch(() => {});
  }
}

function remember(jar, setCookie) {
  const [pair, ...attributes] = setCookie.split(";").map((part) => part.trim());
  const at = pair.indexOf("=");
  const value = (name) => attributes.find((a) => a.toLowerCase().startsWith(`${name}=`))?.slice(name.length + 1);
  const maxAge = value("max-age");
  const expired = maxAge !== undefined ? Number(maxAge) <= 0 : Date.parse(value("expires") ?? "") <= Date.now();
  if (expired) jar.delete(pair.slice(0, at));
  else jar.set(pair.slice(0, at), pair.slice(at + 1));
}

function parse(bytes, method) {
  const end = find(bytes, "\r\n\r\n", 0);
  const [statusLine, ...lines] = latin1(bytes.subarray(0, Math.max(end, 0))).split("\r\n");
  const m = /^HTTP\/1\.[01] (\d{3}) ?(.*)$/.exec(statusLine);
  if (!m) throw new Error("the guest closed the connection without an HTTP answer");
  const headers = lines.map((line) => {
    const colon = line.indexOf(":");
    return [line.slice(0, colon).toLowerCase(), line.slice(colon + 1).trim()];
  });
  const header = (name) => headers.find(([k]) => k === name)?.[1];

  let body = bytes.subarray(end + 4);
  const length = header("content-length");
  if (method === "HEAD") body = new Uint8Array(0);
  else if (/chunked/i.test(header("transfer-encoding") ?? "")) body = dechunk(body);
  else if (length !== undefined && body.length < Number(length)) throw new Error("the guest's answer was cut off");
  return {
    status: Number(m[1]), statusText: m[2], body,
    headers: headers.filter(([k]) => !/^(transfer-encoding|connection|keep-alive)$/.test(k)),
  };
}

function dechunk(bytes) {
  const chunks = [];
  for (let at = 0; ;) {
    const line = find(bytes, "\r\n", at);
    const size = line < 0 ? NaN : parseInt(latin1(bytes.subarray(at, line)), 16);
    if (!(line + 2 + size <= bytes.length)) throw new Error("the guest's answer was cut off");
    if (size === 0) return join(chunks);
    chunks.push(bytes.subarray(line + 2, line + 2 + size));
    at = line + 2 + size + 2;
  }
}

function find(bytes, text, from) {
  const wanted = latin1Bytes(text);
  for (let i = from; i <= bytes.length - wanted.length; i++) {
    if (wanted.every((b, j) => bytes[i + j] === b)) return i;
  }
  return -1;
}

function join(chunks) {
  const all = new Uint8Array(chunks.reduce((n, c) => n + c.length, 0));
  let at = 0;
  for (const c of chunks) { all.set(c, at); at += c.length; }
  return all;
}

// Not TextDecoder("latin1"), which is windows-1252.
const latin1 = (bytes) => Array.from(bytes, (b) => String.fromCharCode(b)).join("");
const latin1Bytes = (text) => Uint8Array.from(text, (c) => c.charCodeAt(0));
