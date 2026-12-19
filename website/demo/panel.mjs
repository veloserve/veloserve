// VeloPanel in the demo: its configuration, the system commands it needs, and one website.
export const ADMIN = { username: "admin", password: "demo-panel-1" };
export const DOMAIN = "demo.test";
export const HOME = "/home/demo";

// Alpine has no systemd and only small versions of some commands. These stand in for what the panel runs.
export const programs = {
    "/usr/bin/systemctl": `#!/bin/sh
action= units= now=
for arg; do
    case "$arg" in
        --now) now=1 ;;
        -*) ;;
        *) if [ -z "$action" ]; then action=$arg; else units="$units \${arg%.service}"; fi ;;
    esac
done
case "$action" in
    enable) [ -n "$now" ] || exit 0; action=start ;;
    disable) [ -n "$now" ] || exit 0; action=stop ;;
esac
running() { [ -f "$pid" ] && kill -0 "$(cat "$pid")" 2> /dev/null; }
start() {
    running && return
    [ -f "$unit" ] || { echo "Unit $name.service not found." >&2; return 5; }
    setsid sh -c "echo \\$\\$ > $pid; exec $(sed -n 's/^ExecStart=//p' "$unit")" >> "/var/log/$name.log" 2>&1 < /dev/null &
    sleep 0.3
    running
}
stop() {
    running && kill "$(cat "$pid")"
    i=0
    while running && [ $i -lt 30 ]; do sleep 0.1; i=$((i + 1)); done
    running && kill -9 "$(cat "$pid")"
    rm -f "$pid"
}
for name in $units; do
    unit=/etc/systemd/system/$name.service
    pid=/run/$name.pid
    case "$action" in
        start) start || exit ;;
        stop) stop ;;
        *restart*|reload) stop; start || exit ;;
        is-active) if running; then echo active; else echo inactive; exit 3; fi ;;
        show) if running; then cat "$pid"; else echo 0; fi ;;
        cat) cat "$unit" || exit ;;
        status) if running; then echo "$name.service: active (running)"; else echo "$name.service: inactive (dead)"; exit 3; fi ;;
    esac
done
exit 0
`,
    "/usr/sbin/useradd": `#!/bin/sh
# useradd -m -d <home> -s <shell> <user>
exec adduser -D -h "$3" -s /bin/sh "$6"
`,
    "/usr/sbin/userdel": `#!/bin/sh
# userdel [-r] <user>
for user; do :; done
home=$(awk -F: -v user="$user" '$1 == user { print $6 }' /etc/passwd)
deluser "$user" || exit
[ "$1" != -r ] || case "$home" in /home/?*) rm -rf "$home" ;; esac
`,
    "/usr/bin/bash": `#!/bin/sh
exec sh "$@"
`,
    "/usr/local/bin/ps": `#!/bin/sh
[ "$1" = aux ] || exec /bin/ps "$@"
/bin/ps -o user,pid,vsz,rss,tty,stat,time,args | awk 'NR > 1 {
    command = $8
    for (i = 9; i <= NF; i++) command = command " " $i
    print $1, $2, "0.0", "0.0", $3, $4, $5, $6, "-", $7, command
}'
`,
    "/usr/bin/timedatectl": `#!/bin/sh
case "$1" in
    show) cat /etc/timezone 2> /dev/null || echo UTC ;;
    set-timezone) echo "$2" > /etc/timezone ;;
esac
`,
    "/usr/bin/hostnamectl": `#!/bin/sh
[ "$1" = set-hostname ] && hostname "$2"
`,
};

export const files = {
    "/etc/veloserve/velopanel.toml": `bind_address = "127.0.0.1"
bind_port = 7070
database_url = "sqlite:///var/lib/velopanel/velopanel.db?mode=rwc"
license_key_path = "/etc/veloserve/license.key"
# Only in this demo. On a real server, admins have to use two-factor login.
require_admin_two_factor = false
server_hostname = "panel.demo.test"
home_base = "/home"
veloserve_config_path = "/etc/veloserve/veloserve.toml"
rate_limit_rps = 100
# The demo has no network, so there are no certificates to renew.
ssl_auto_renew_interval_hours = 0
disk_usage_interval_secs = 60
`,
    "/etc/systemd/system/velopanel.service": "[Service]\nExecStart=/usr/local/bin/velopanel\n",
};

/** Does what an admin does first: creates the admin, a package, and an account with a website. */
export async function setUp(browser) {
    let session;
    async function api(method, path, body) {
        const answer = await browser.request({
            host: "localhost", port: 7070, method, path, body: JSON.stringify(body),
            headers: [["Content-Type", "application/json"], ...(session ? [["X-VeloPanel-Session", session]] : [])],
        });
        const result = JSON.parse(new TextDecoder().decode(answer.body));
        if (!result.ok) throw new Error(`${path}: ${result.error}`);
        return result.data;
    }
    session = (await api("POST", "/api/auth/setup", ADMIN)).session_key;
    await api("POST", "/api/packages", {
        name: "demo", disk_quota_mb: 100, bandwidth_quota_mb: 1000,
        max_domains: 1, max_databases: 0, max_email_accounts: 0, max_ftp_accounts: 0,
    });
    await api("POST", "/api/accounts", {
        username: "demo", domain: DOMAIN, email: `you@${DOMAIN}`, password: ADMIN.password, plan: "demo",
    });
    return session;
}

/** Shows the panel in the frame, signed in. Its requests arrive here from panel-sw.mjs. */
export async function showPanel(frame, browser, session) {
    const worker = await navigator.serviceWorker.register("/demo/panel-sw.mjs", { scope: "/demo/panel/", updateViaCache: "none" });
    const installing = worker.installing ?? worker.waiting;
    if (installing) {
        await new Promise((resolve) => {
            const look = () => installing.state === "activated" && resolve();
            installing.addEventListener("statechange", look);
            look();
        });
    }

    const tab = crypto.randomUUID();
    const channel = new BroadcastChannel(`veloserve-demo-${tab}`);
    channel.addEventListener("message", async ({ data }) => {
        if (!data.request) return;
        try {
            const { status, headers, body } = await browser.request({ host: "localhost", port: 7070, ...data.request });
            channel.postMessage({ answerTo: data.id, status, headers, body });
        } catch (error) {
            channel.postMessage({ answerTo: data.id, error: `VeloPanel does not answer: ${error.message}` });
        }
    });
    localStorage.setItem("velopanel_session", session);
    frame.src = `/demo/panel/?tab=${tab}`;
}
