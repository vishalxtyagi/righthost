#!/usr/bin/env python3
"""Compares RightHost with a real Apache server on the same small websites.

Needs Linux with apache2, mod_php and php-cgi. Each site below is requested
from both servers, and every difference in status, redirect or page is shown.

Usage: python3 tests/compare_with_apache.py target/debug/righthost
"""

import http.client
import os
import re
import subprocess
import sys
import tempfile
import time
from pathlib import Path

APACHE_PORT, OUR_PORT = 18080, 18081
SHOW = (
    "<?php header('Content-Type: text/plain'); foreach (['REQUEST_URI', 'QUERY_STRING',"
    " 'SCRIPT_NAME', 'PATH_INFO', 'PHP_SELF', 'REQUEST_METHOD', 'HTTP_AUTHORIZATION', 'REDIRECT_STATUS']"
    " as $n) echo $n, '=', $_SERVER[$n] ?? '', \"\\n\"; echo basename(__FILE__), json_encode([$_GET, $_POST]);"
)
WORDPRESS = """
# BEGIN WordPress
<IfModule mod_rewrite.c>
RewriteEngine On
RewriteRule .* - [E=HTTP_AUTHORIZATION:%{HTTP:Authorization}]
RewriteBase /
RewriteRule ^index\\.php$ - [L]
RewriteCond %{REQUEST_FILENAME} !-f
RewriteCond %{REQUEST_FILENAME} !-d
RewriteRule . /index.php [L]
</IfModule>
# END WordPress
"""
LARAVEL = """
<IfModule mod_rewrite.c>
    <IfModule mod_negotiation.c>
        Options -MultiViews -Indexes
    </IfModule>
    RewriteEngine On
    RewriteCond %{HTTP:Authorization} .
    RewriteRule .* - [E=HTTP_AUTHORIZATION:%{HTTP:Authorization}]
    RewriteCond %{REQUEST_FILENAME} !-d
    RewriteCond %{REQUEST_URI} (.+)/$
    RewriteRule ^ %1 [L,R=301]
    RewriteCond %{REQUEST_FILENAME} !-d
    RewriteCond %{REQUEST_FILENAME} !-f
    RewriteRule ^ index.php [L]
</IfModule>
"""
SYMFONY = """
DirectoryIndex index.php
<IfModule mod_rewrite.c>
    RewriteEngine On
    RewriteCond %{REQUEST_URI}::$0 ^(/.+)/(.*)::\\2$
    RewriteRule .* - [E=BASE:%1]
    RewriteCond %{ENV:REDIRECT_STATUS} =""
    RewriteRule ^index\\.php(?:/(.*)|$) %{ENV:BASE}/$1 [R=301,L]
    RewriteCond %{REQUEST_FILENAME} !-f
    RewriteRule ^ %{ENV:BASE}/index.php [L]
</IfModule>
"""
CODEIGNITER = """
RewriteEngine on
RewriteCond $1 !^(index\\.php|assets|robots\\.txt)
RewriteCond %{REQUEST_FILENAME} !-f
RewriteCond %{REQUEST_FILENAME} !-d
RewriteRule ^(.*)$ index.php/$1 [L,QSA]
"""
CUSTOM = """
Options -Indexes
DirectoryIndex start.html index.php
ErrorDocument 404 /missing.html
ErrorDocument 403 "Keep out"
Redirect 301 /old /new
Redirect gone /removed
RedirectMatch 302 ^/blog/(\\d+)$ /post.php?id=$1
Header set X-Test "hello there"
AddType text/x-special .special
<FilesMatch "\\.(bak|sql|ini)$">
  Require all denied
</FilesMatch>
<Files "secret.txt">
  Require all denied
</Files>
RewriteEngine On
RewriteRule ^product/([0-9]+)/?$ post.php?id=$1 [L,QSA]
RewriteRule ^plain/([a-z]+)$ post.php?name=$1 [L]
RewriteRule ^drop$ post.php? [L]
RewriteRule ^discard$ post.php [L,QSD]
RewriteRule ^go/(.+)$ /target/$1 [R=302,L]
RewriteRule ^gone-too$ - [G]
RewriteRule ^private/ - [F]
RewriteRule ^UPPER$ post.php?case=1 [NC,L]
RewriteCond %{QUERY_STRING} ^page=(\\d+)$
RewriteRule ^list$ post.php?p=%1 [L]
RewriteCond %{HTTP_USER_AGENT} robot [NC,OR]
RewriteCond %{QUERY_STRING} robot
RewriteRule ^who$ post.php?robot=yes [L]
RewriteRule ^who$ post.php?robot=no [L]
RewriteCond %{REQUEST_METHOD} =POST
RewriteRule ^form$ post.php?posted=1 [L]
RewriteRule ^form$ post.php?posted=0 [L]
RewriteRule ^chain1$ step [C]
RewriteRule ^step$ post.php?chained=1 [L]
RewriteRule ^skip$ - [S=1]
RewriteRule ^skip$ post.php?skipped=no [L]
RewriteRule ^skip$ post.php?skipped=yes [L]
RewriteCond %{REQUEST_FILENAME}.php -f
RewriteRule ^([^.]+)$ $1.php [L]
RewriteRule !^(post|start|index|missing|new|sub|a|\\.) - [E=x:1]
"""
SITES = {
    "wordpress": {
        ".htaccess": WORDPRESS, "index.php": SHOW, "wp-login.php": SHOW, "style.css": "body{}",
        "wp-admin/index.php": SHOW, "wp-content/a.txt": "file",
    },
    "laravel": {".htaccess": LARAVEL, "index.php": SHOW, "robots.txt": "robots", "img/x.svg": "<svg/>"},
    "symfony": {".htaccess": SYMFONY, "index.php": SHOW, "app.css": "a{}"},
    "codeigniter": {".htaccess": CODEIGNITER, "index.php": SHOW, "assets/a.js": "1"},
    "custom": {
        ".htaccess": CUSTOM, "start.html": "start", "post.php": SHOW, "missing.html": "custom 404",
        "dump.sql": "x", "secret.txt": "x", "a.special": "s", "sub/file.txt": "sub", "about.php": SHOW,
        "private/x.txt": "x", "a b.txt": "space", "new/index.php": SHOW,
    },
    "nested": {
        ".htaccess": "RewriteEngine On\nRewriteRule ^x$ index.php?from=outer [L]\nRewriteRule ^sub/y$ index.php?from=outer-y [L]\n",
        "index.php": SHOW,
        "sub/.htaccess": "RewriteEngine On\nRewriteRule ^x$ inner.php?from=inner [L]\n",
        "sub/inner.php": SHOW,
        "quiet/.htaccess": "Options -Indexes\n", "quiet/f.txt": "f",
        "off/.htaccess": "RewriteEngine Off\n", "off/x.txt": "off",
        "closed/.htaccess": "Require all denied\n", "closed/f.txt": "f",
        "based/.htaccess": "RewriteEngine On\nRewriteBase /based/\nRewriteCond %{REQUEST_FILENAME} !-f\nRewriteRule ^(.*)$ page.php?q=$1 [L,QSA]\n",
        "based/page.php": SHOW,
    },
    "fallback": {".htaccess": "FallbackResource /index.php\n", "index.php": SHOW, "a.txt": "a"},
    "loop": {".htaccess": "RewriteEngine On\nRewriteRule ^(.*)$ x/$1 [L]\n", "index.php": SHOW},
    "plain-php": {
        "index.php": SHOW, "status.php": "<?php http_response_code(503); echo 'busy';",
        "go.php": "<?php header('Location: /index.php');", "made.php": "<?php header('Location: /x', true, 201);",
        "cookies.php": "<?php setcookie('a','1'); setcookie('b','2'); echo 'c';",
        "raw.php": "<?php header('Content-Type: text/plain'); echo strlen(file_get_contents('php://input'));",
        "text.php": "<?php header('Content-Type: text/plain'); echo 'x';", "info.php": SHOW,
    },
}
COMMON = ["/", "/index.php", "/index.php?a=1", "/nope", "/nope/deeper?x=1", "/index.php/extra/path?q=2", "/.htaccess", "/a%20b.txt"]
PATHS = {
    "wordpress": ["/hello-world/", "/2026/12/post?x=1", "/wp-login.php?a=b", "/style.css", "/wp-admin/", "/wp-admin", "/wp-content/a.txt", "/wp-content/none.txt", "/%E0%A4%B9"],
    "laravel": ["/users/5", "/users/5/", "/users/?a=1", "/robots.txt", "/img/x.svg", "/img", "/img/", "/a/b/c/"],
    "symfony": ["/blog/list", "/app.css", "/index.php/blog", "/blog?x=1"],
    "codeigniter": ["/user/view/5?tab=1", "/assets/a.js", "/assets/none.js", "/user"],
    "custom": [
        "/old", "/old/deep?x=1", "/older", "/removed", "/blog/12", "/dump.sql", "/secret.txt", "/a.special", "/sub/", "/sub",
        "/sub/file.txt", "/product/7", "/product/7/?x=1", "/plain/abc?x=1", "/drop?x=1", "/discard?x=1", "/go/a/b?q=1",
        "/go/a%20b", "/gone-too", "/private/x.txt", "/upper", "/list?page=3", "/list", "/who", "/who?robot", "/form",
        "/chain1", "/skip", "/about", "/a%20b.txt", "/new", "/new/",
    ],
    "nested": ["/x", "/sub/x", "/sub/y", "/sub/z", "/quiet/", "/quiet/f.txt", "/off/x", "/off/x.txt", "/closed/f.txt", "/closed/", "/based/one/two?z=1", "/based/", "/based/page.php"],
    "fallback": ["/any/thing?x=1", "/a.txt"],
    "loop": [],
    "plain-php": ["/status.php", "/go.php", "/made.php", "/cookies.php", "/text.php", "/info.php/a/b?c=d", "/info.php?x=%26&y[]=1&y[]=2"],
}
# Known and intended differences.
INTENDED = {
    # Without rules, addresses with no file go to index.php, as with "php -S".
    ("plain-php", "/nope"), ("plain-php", "/nope/deeper?x=1"),
}


def apache(root, folder):
    modules = "/usr/lib/apache2/modules"
    php = next(Path(modules).glob("libphp*.so"))
    names = ["mpm_prefork", "authz_core", "authz_host", "dir", "mime", "rewrite", "headers", "alias", "autoindex", "negotiation"]
    loads = "\n".join(f"LoadModule {n}_module {modules}/mod_{n}.so" for n in names)
    config = folder / "apache.conf"
    config.write_text(f"""
ServerRoot {folder}
PidFile {folder}/apache.pid
Listen 127.0.0.1:{APACHE_PORT}
ServerName localhost
User www-data
Group www-data
{loads}
LoadModule php_module {php}
TypesConfig /etc/mime.types
ErrorLog {folder}/apache.log
DocumentRoot {root}
DirectoryIndex index.html index.htm index.php
<Directory {root}>
  Options Indexes FollowSymLinks
  AllowOverride All
  Require all granted
</Directory>
<FilesMatch "\\.php$">
  SetHandler application/x-httpd-php
</FilesMatch>
<FilesMatch "^\\.ht">
  Require all denied
</FilesMatch>
""")
    return subprocess.Popen(["apache2", "-DFOREGROUND", "-f", str(config)], start_new_session=True)


def ask(port, path, method="GET", body=None, headers=None):
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
    connection.request(method, path, body, {"Host": f"localhost:{port}", "Accept": "*/*", **(headers or {})})
    answer = connection.getresponse()
    text = answer.read().decode("utf-8", "replace").replace(str(port), "PORT")
    place = (answer.getheader("Location") or "").replace(f"http://localhost:{port}", "")
    kind = (answer.getheader("Content-Type") or "").split(";")[0]
    connection.close()
    page = text if answer.status == 200 and "Index of" not in text and "<ul class" not in text else ""
    if answer.status == 404 and "custom" in text or answer.status == 403 and "Keep" in text or answer.status == 503:
        page = text
    # Apache notes an internal redirect here and php-cgi always needs 200.
    page = re.sub(r"REDIRECT_STATUS=.*\n", "", page)
    cookies = sorted(v for n, v in answer.getheaders() if n.lower() == "set-cookie")
    return {
        "status": answer.status, "place": place, "page": page, "cookies": cookies,
        "kind": kind if answer.status == 200 else "", "test": answer.getheader("X-Test") if answer.status == 200 else "",
    }


def wait(port):
    for _ in range(100):
        try:
            http.client.HTTPConnection("127.0.0.1", port, timeout=1).connect()
            return
        except OSError:
            time.sleep(0.05)
    sys.exit(f"Nothing answers on port {port}.")


def main():
    program = Path(sys.argv[1]).resolve()
    total = different = 0
    with tempfile.TemporaryDirectory() as temp:
        folder = Path(temp)
        folder.chmod(0o755)
        for name, files in SITES.items():
            root = folder / name
            for file, content in files.items():
                (root / file).parent.mkdir(parents=True, exist_ok=True)
                (root / file).write_text(content)
            (root / "a b.txt").write_text("space")
            servers = [
                apache(root, folder),
                subprocess.Popen([program, root, "--port", str(OUR_PORT), "--no-browser"], stdout=subprocess.DEVNULL),
            ]
            try:
                wait(APACHE_PORT), wait(OUR_PORT)
                asks = [(p, {}) for p in COMMON + PATHS[name]]
                if name == "wordpress":
                    asks.append(("/x", {"headers": {"Authorization": "Basic YTpi"}}))
                if name in ("custom", "plain-php"):
                    form = {"Content-Type": "application/x-www-form-urlencoded"}
                    asks.append(("/form" if name == "custom" else "/info.php", {"method": "POST", "body": "a=1&b=x%20y", "headers": form}))
                if name == "plain-php":
                    asks.append(("/raw.php", {"method": "POST", "body": b"\0\xff" * 1500000}))
                    asks.append(("/raw.php", {"method": "PUT", "body": b"abc"}))
                for path, options in asks:
                    total += 1
                    theirs, ours = ask(APACHE_PORT, path, **options), ask(OUR_PORT, path, **options)
                    if theirs != ours and (name, path) not in INTENDED:
                        different += 1
                        print(f"\n{name} {options.get('method', 'GET')} {path}")
                        for key in theirs:
                            if theirs[key] != ours[key]:
                                print(f"  {key}\n    apache    {theirs[key]!r}\n    righthost {ours[key]!r}")
            finally:
                for server in servers:
                    server.terminate()
                for server in servers:
                    server.wait()
    print(f"\n{total} requests, {different} different")
    return different != 0


if __name__ == "__main__":
    sys.exit(main())
