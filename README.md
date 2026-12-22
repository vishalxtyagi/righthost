# RightHost

Right-click any folder on Windows and it opens at a live `http://localhost` URL.
Right-click any file and it opens on your phone.

It is one 2 MB program, written in Rust. There is no account, no cloud, no
background service and nothing to install on the phone.

## Install

1. Download `righthost.exe` from the
   [latest release](https://github.com/vishalxtyagi/righthost/releases/latest) and
   double-click it. It isn't signed yet, so Windows may ask you to confirm.
2. Right-click a folder. On Windows 11, choose **Show more options** first, or
   hold Shift as you right-click.

It needs no administrator rights. To remove it, use **Installed apps** in Windows
Settings.

## Open with local server

Right-click a folder, the empty space inside one, a drive, or an HTML or PHP file.

- **Live reload.** Save a file and the page refreshes. A CSS change shows without
  a reload, so forms and scroll position stay as they were.
- **PHP.** Pages run through the PHP that you already have. RightHost finds it in
  your PATH or through Windows, wherever XAMPP, Laragon or WampServer is. If there is
  none, it offers to install PHP for you.
- **`.htaccess`.** Rewrites, redirects, error pages, access rules and headers work,
  so WordPress, Laravel, Symfony and CodeIgniter addresses open as they do online.
- **Built apps.** Routes such as `/settings` open in the built files of a React,
  Vue or Vite app.
- **Several sites at once.** Each folder gets its own port, from 8000 up. A port that
  Apache, nginx or another server uses is passed over.

## Share with phone

Right-click files or folders and scan the QR code with the phone's camera.

- **Computer to phone.** Open, play or download what you shared. Right-click more
  files and they appear on the open phone page by themselves.
- **Phone to computer.** Choose photos or files on the same page. They are saved in
  `Downloads\RightHost`.
- **Websites too.** Share an HTML file, or a folder with a website, to test it on the
  phone with live reload.

The first time, Windows asks whether RightHost may use the network. Allow it for
private networks, or the phone can't connect.

## Is it safe?

- The local server accepts connections from your own computer only.
- Sharing works only on your own network, and only with the random key in the QR
  code. It ends when you close the window.
- Hidden files such as `.env` and `.git` are never sent to other devices. A whole
  drive or user folder can't be shared.
- Files from the phone are kept apart from what you share, never replace a file,
  and are marked as downloads, so Windows warns before running one.
- Other websites can't read your local server through your browser.
- Sharing uses plain HTTP, so don't use it for private files on a public Wi-Fi.
- Opening a folder with PHP files runs that code. Do it only with code you trust.

## What it doesn't do

- It doesn't include PHP or a database. WordPress still needs MySQL running.
- It doesn't replace the development server of Next.js, Vite and similar tools.
- In `.htaccess`, password protection, proxying, `<If>` and `<Limit>` are skipped, and
  the window says so. Redirects to https or to the live domain are skipped too, so
  you stay on the copy that you are testing.

## Command line

```
righthost <folder or page>          open it with a local server
righthost --share <file or folder>  share it with a phone
righthost --help                    see every option
```

## Build and test

```
cargo build --release
cargo test
```

`tests/compare_with_apache.py` sends the same requests to RightHost and to a real
Apache server on Linux and shows every difference.

See [CONTRIBUTING.md](CONTRIBUTING.md) for how changes and releases are made.

## Licence

[MIT](LICENSE)
