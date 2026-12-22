// Added by RightHost while you test. It refreshes the page after a save.
(function () {
  var version = new URL(document.currentScript.src).searchParams.get("v");
  var source = null;

  function refreshStyles() {
    document.querySelectorAll('link[rel~="stylesheet"]').forEach(function (link) {
      var url = new URL(link.href, location.href);
      if (url.origin !== location.origin) return;
      url.searchParams.set("_righthost", version);
      var fresh = link.cloneNode();
      fresh.href = url.href;
      fresh.onload = fresh.onerror = function () { link.remove(); };
      link.after(fresh);
    });
  }

  function connect() {
    // Browsers allow six open connections to one server, so hidden tabs let go.
    if (source || document.hidden) return;
    source = new EventSource("/__righthost__/events?v=" + encodeURIComponent(version));
    source.onmessage = function (event) {
      var change = JSON.parse(event.data);
      if (change.version === version) return;
      version = change.version;
      if (change.css) {
        refreshStyles();
        disconnect(); // The next connection starts from the new version.
        connect();
      } else {
        location.reload();
      }
    };
  }

  function disconnect() {
    if (source) source.close();
    source = null;
  }

  document.addEventListener("visibilitychange", function () {
    if (document.hidden) disconnect(); else connect();
  });
  window.addEventListener("pagehide", disconnect);
  window.addEventListener("pageshow", connect);
  connect();
})();
