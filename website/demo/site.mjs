// The website and the configuration inside the demo.
export const TOKEN = "demo-token";

const style = `body{font:17px/1.55 system-ui,sans-serif;max-width:560px;margin:32px auto;padding:0 20px;color:#1a1a1a}
h1{font-size:28px;line-height:1.2}a{color:#c2410c}.time{font:600 20px ui-monospace,monospace;background:#fff4ec;padding:12px 16px;border-radius:8px}
input,button{font:inherit;padding:8px 12px;border:1px solid #bbb;border-radius:6px}button{background:#c2410c;color:#fff;border-color:#c2410c}`;

export const site = {
    "index.php": `<?php
if (strtok($_SERVER['REQUEST_URI'], '?') !== '/') {
    http_response_code(404);
    exit('<h1>Not found</h1><p><a href="/">Back to the start</a></p>');
}
$name = 'VeloServe';
?>
<!DOCTYPE html>
<style><?php readfile(__DIR__ . '/style.css'); ?></style>

<h1>Hello from <?= $name ?>!</h1>
<p>PHP <?= PHP_VERSION ?> made this page at</p>
<p class="time"><?= DateTime::createFromFormat('U.u', sprintf('%.6F', microtime(true)))->format('H:i:s.v') ?> UTC</p>
<p>Load it again. If the time stays the same, the page came from the cache and PHP did not run.</p>
<p><a href="/guestbook.php">Guestbook</a> (a page that is never cached)</p>
`,
    "guestbook.php": `<?php
header('Cache-Control: no-store');
$file = '/srv/data/guestbook.txt';
if (trim($_POST['message'] ?? '') !== '') {
    file_put_contents($file, substr(str_replace(["\\r", "\\n"], ' ', $_POST['message']), 0, 200) . "\\n", FILE_APPEND);
}
$messages = is_file($file) ? array_reverse(file($file, FILE_IGNORE_NEW_LINES)) : [];
?>
<!DOCTYPE html>
<style><?php readfile(__DIR__ . '/style.css'); ?></style>

<h1>Guestbook</h1>
<form method="post" action="/guestbook.php">
    <input name="message" maxlength="200" aria-label="Message" placeholder="Your message" required>
    <button>Add</button>
</form>
<ul>
<?php foreach ($messages as $message): ?>
    <li><?= htmlspecialchars($message) ?></li>
<?php endforeach ?>
</ul>
<p><a href="/">Back to the start</a></p>
`,
    "style.css": style,
    ".env": "DB_PASSWORD=not-a-real-password\n",
};

// The website VeloPanel manages. Not cached, so that a change made in the panel shows at once.
export const panelIndex = `<?php
header('Cache-Control: no-store');
$name = 'VeloPanel';
?>
<!DOCTYPE html>
<style><?php readfile(__DIR__ . '/style.css'); ?></style>

<h1>Hello from <?= $name ?>!</h1>
<p>This is the website of the account <b>demo</b>. PHP <?= PHP_VERSION ?> made this page at</p>
<p class="time"><?= date('H:i:s') ?> UTC</p>
<p>Change this page under <b>Files</b> in VeloPanel, then load it again.</p>
<p><a href="/guestbook.php">Guestbook</a></p>
`;

export const config = `[server]
listen = "127.0.0.1:80"

[api]
tokens = ["${TOKEN}"]

[php]
enable = true
binary_path = "/usr/bin/php-cgi"
workers = 2
memory_limit = "64M"

[cache]
enable = true
memory_limit = "32M"
disk_path = "/var/cache/veloserve"

[[virtualhost]]
domain = "*"
root = "/srv/www"
index = ["index.php", "index.html"]
`;

export const welcome = (version, www, withPanel) => `VeloServe ${version} is running.

  Website        ${www}
  Configuration  /etc/veloserve/veloserve.toml
  Live log       tail -f ${withPanel ? `/var/log/veloserve.log
  Web server     systemctl status veloserve` : `/var/log/veloserve/veloserve.log
  Cache numbers  wget -qO- --header "Authorization: Bearer $VELOSERVE_API_TOKEN" localhost/api/v1/cache/stats`}

`;
