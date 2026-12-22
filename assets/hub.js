(function () {
  var lists = document.getElementById("lists");
  var last = null;

  function refresh() {
    return fetch("/__righthost__/lists").then(function (answer) {
      if (!answer.ok) throw new Error(answer.status);
      return answer.text();
    }).then(function (html) {
      // The computer escapes every name in this text.
      if (last !== null && html !== last) lists.innerHTML = html;
      last = html;
      document.body.style.opacity = "";
    }).catch(function () {
      document.body.style.opacity = ".5"; // The computer stopped sharing.
    });
  }
  (function repeat() {
    refresh().then(function () { setTimeout(repeat, 2000); });
  })();
  document.addEventListener("visibilitychange", function () {
    if (!document.hidden) refresh();
  });

  var pick = document.getElementById("pick");
  if (!pick) return;
  var input = document.getElementById("files");
  var status = document.getElementById("sending");
  pick.onclick = function () { input.click(); };

  function send(file, label) {
    return new Promise(function (resolve, reject) {
      var request = new XMLHttpRequest();
      request.open("PUT", "/__righthost__/send?name=" + encodeURIComponent(file.name));
      request.setRequestHeader("X-RightHost", "1");
      request.upload.onprogress = function (event) {
        var percent = event.total ? Math.floor(100 * event.loaded / event.total) : 0;
        status.textContent = "Sending " + label + ", " + percent + "%";
      };
      request.onload = function () {
        if (request.status === 201) resolve(); else reject(new Error(file.name));
      };
      request.onerror = function () { reject(new Error(file.name)); };
      request.send(file);
    });
  }

  input.onchange = function () {
    var files = Array.from(input.files);
    var failed = [];
    if (!files.length) return;
    pick.disabled = true;
    files.reduce(function (before, file, i) {
      return before.then(function () {
        return send(file, files.length > 1 ? (i + 1) + " of " + files.length : file.name);
      }).catch(function () { failed.push(file.name); });
    }, Promise.resolve()).then(function () {
      status.textContent = failed.length ? "Not sent: " + failed.join(", ") + ". Try again."
        : files.length === 1 ? "Sent." : "All " + files.length + " files sent.";
      pick.disabled = false;
      input.value = "";
      refresh();
    });
  };
})();
