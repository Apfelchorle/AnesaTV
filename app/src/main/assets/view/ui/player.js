(function () {
  "use strict";

  var huri = location.search;
  if (huri.length === 0) return;

  function $p(c, d) {
    var msg = JSON.stringify({ vcmd: c, val: d });
    parent.postMessage(msg, location.origin);
  }

  function fail(message) {
    console.warn("[player] " + message);
    $p("error", message);
  }

  function isLoopbackHost(host) {
    return host === "127.0.0.1" || host === "localhost" || host === "[::1]" || host === "::1";
  }

  var uri = huri.substring(1);
  var puri;
  try {
    puri = new URL(uri);
  } catch (e) {
    fail("Invalid stream URL");
    return;
  }

  var isTorrentProxy = puri.origin === location.origin &&
    (puri.pathname === "/__torrentstream/" || puri.pathname.indexOf("/__torrentstream/") === 0);
  var isLoopbackDirect = puri.protocol === "http:" && isLoopbackHost(puri.hostname);
  if (!isTorrentProxy && !isLoopbackDirect) {
    fail("Unsupported stream source");
    return;
  }

  var streamPath = puri.pathname.toLowerCase();
  if (isTorrentProxy) {
    var inner;
    try {
      inner = new URL(puri.searchParams.get("url") || "");
    } catch (e) {
      fail("Invalid torrent stream target");
      return;
    }
    if (inner.protocol !== "http:" || !isLoopbackHost(inner.hostname)) {
      fail("Invalid torrent stream target");
      return;
    }
    streamPath = inner.pathname.toLowerCase();
  }

  var player = document.getElementById("player");
  var vtype = "video/mp4";
  if (streamPath.endsWith(".m3u8")) {
    vtype = "application/x-mpegURL";
  } else if (streamPath.endsWith(".webm")) {
    vtype = "video/webm";
  }

  var video = videojs("player", {
    fluid: true,
    controls: false,
    autoplay: true,
    preload: "auto",
    responsive: true,
    sources: [{
      src: uri,
      type: vtype
    }]
  });

  var vidVars = {
    res: "",
    quality: 0,
    lang: "",
    langavail: "-"
  };

  function timing() {
    return {
      position: video.currentTime(),
      duration: video.duration(),
      buffer: video.bufferedEnd()
    };
  }
  function resolution() {
    return video.videoWidth() + "," + video.videoHeight();
  }
  function setquality(v) {
    var res = [];
    var ql = video.qualityLevels();
    if (ql.length > 0) {
      for (var i = 0; i < ql.length; i++) {
        res.push(ql[i].height);
      }
      res.sort(function (a, b) { return b - a; });
      var selHeight = (v > 0 && res.length >= v) ? res[v - 1] : 0;
      window._selHeight = selHeight;
      window._rres = res;
      for (var j = 0; j < ql.length; j++) {
        if (v == 0) {
          ql[j].enabled = true;
        } else if (selHeight == ql[j].height) {
          ql[j].enabled = true;
          window._sv = ql[j];
        } else {
          ql[j].enabled = false;
        }
      }
      vidVars.res = "";
    }
  }
  function setlang(v, nm) {
    if (!nm) {
      nm = 0;
    } else if (nm > 600) {
      return;
    }
    try {
      var l = video.audioTracks_.length;
      var lsel = [""];
      if (l > 1) {
        var st = false;
        var vl = v.toLowerCase();
        for (var i = 1; i < l; i++) {
          try {
            var lb = video.audioTracks_[i].label;
            if (!lb) lb = "";
            else lb = lb.toLowerCase().substring(0, 3);
            if (lb == vl) {
              st = true;
              video.audioTracks_[i].enabled = true;
              console.log("PLAYER LANG SELECT: " + i + " -> " + lb);
            }
            lsel.push(lb);
          } catch (ee) {
            console.log("ERR PLAYER: " + ee);
          }
        }
        if (!st) {
          video.audioTracks_[0].enabled = true;
          console.log("PLAYER LANG SELECT: Default");
        }
      } else if (l == 0) {
        setTimeout(function () { setlang(vidVars.lang, ++nm); }, 100 + nm);
        return;
      }
      var lav = lsel.join(",");
      if (vidVars.langavail != lav) {
        console.log("PLAYER LANG AVAIL: " + l + " = " + lav);
        $p("langavail", lav);
      }
    } catch (e1) {}
  }
  window._sq = setquality;
  var need_send_play = false;

  video.on("ready", function () {
    $p("ready", timing());
    console.log("Ready");
  });
  video.on("loadedmetadata", function () {
    setquality(vidVars.quality);
    console.warn("loadedmetadata");
  });
  video.on("play", function () {
    if (video.duration() > 0) {
      $p("time", timing());
      $p("play", 1);
      console.log("Play");
    } else {
      need_send_play = true;
    }
  });
  video.on("pause", function () {
    $p("pause", 0);
    console.log("Pause");
  });
  video.on("seeking", function () {
    $p("seek", timing());
  });
  video.on("timeupdate", function () {
    var res = resolution();
    if (vidVars.res != res) {
      $p("resolution", res);
      vidVars.res = res;
    }
    $p("time", timing());
    if (need_send_play) {
      if (video.duration() > 0) {
        need_send_play = false;
        if (!video.paused()) {
          $p("play", 1);
        }
      }
    }
  });
  video.on("ended", function () {
    $p("complete", 0);
    console.log("Ended");
  });
  video.on("error", function () {
    var err = video.error();
    fail("Playback error" + (err && err.message ? ": " + err.message : ""));
  });

  function commandReceiver(c, v) {
    if (c == "play") {
      video.play();
    } else if (c == "quality") {
      vidVars.quality = v;
      setquality(v);
    } else if (c == "audiolang") {
      vidVars.lang = v;
      setlang(v);
    } else if (c == "pause") {
      video.pause();
    } else if (c == "seek") {
      video.currentTime(parseFloat(v));
    } else if (c == "speed") {
      video.playbackRate(v);
    } else if (c == "scale") {
      document.firstElementChild.className = "scale-" + v;
    } else if (c == "ready") {
      // no-op
    }
  }

  window.addEventListener("message", function (e) {
    try {
      if (e.source !== window.parent) return;
      if (e.origin !== location.origin) return;
      var j = JSON.parse(e.data);
      if ("vcmd" in j) {
        commandReceiver(j.vcmd, j.val);
      }
    } catch (e) {}
  });

  $p("initializing", 1);

  video._player = player;
  window._vid = video;
})();
