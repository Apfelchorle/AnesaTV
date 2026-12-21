/*
 * Copyright 2024 amarullz.com
 *
 * Licensed under the Apache License, Version 2.0 (the "License");
 * you may not use this file except in compliance with the License.
 * You may obtain a copy of the License at
 *
 *     http://www.apache.org/licenses/LICENSE-2.0
 *
 * Unless required by applicable law or agreed to in writing, software
 * distributed under the License is distributed on an "AS IS" BASIS,
 * WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 * See the License for the specific language governing permissions and
 * limitations under the License.
 *______________________________________________________________________________
 *
 * Filename    : intercept.js
 * Description : Network request interceptor
 *
 */
const { net, protocol } = require("electron");
const common = require("./common.js");
const axios = require('axios');
const stream = require('stream');
const https = require('https');
const dns = require('dns');
const DoH = require('doh-js-client').DoH;
const dns_google = new DoH('google');
const dns_cloudflare = new DoH('cloudflare');

/* Create axios http instance */
const instance = axios.create({
  dnsServer: '1.1.1.1',
  responseType: 'stream',
  adapter: 'http'
});

/* set DoH */
https.globalAgent = new https.Agent({
  maxSockets:30,
  maxTotalSockets:256,
  keepAlive: true,
  lookup: (hostname, options, callback) => {
    /* Never resolve to loopback/private addresses, whatever the resolver. */
    const finish = (err, addresses) => {
      if (err) return callback(err, null);
      const list = Array.isArray(addresses) ? addresses : (addresses ? [addresses] : []);
      const safe = list.filter(a => !intercept.isBlockedAddress(a.address));
      if (!safe.length) {
        return callback(new Error('host resolves only to non-public addresses'), null);
      }
      if (options && options.all) return callback(null, safe);
      return callback(null, safe[0]);
    };
    if (common.main.vars.httpclient==2){
      return dns.lookup(hostname, options, finish);
    }
    var doh_dns=(common.main.vars.httpclient==0)?dns_google:dns_cloudflare;
    doh_dns.resolve(hostname, 'A')
      .then(function (record) {
        var a=[];
        for (var i=0;i<record.length;i++){
          a.push({
            address: record[i].address,
            family: (record[i].type)==1?4:6
          });
        }
        finish(undefined,a);
      })
      .catch(function (err) {
        finish(true,null);
      });
  }
});


/* intercept class */
const intercept={
  /* Random per-process marker: only internal fetches may bypass routing. */
  bypassToken: require('crypto').randomBytes(16).toString('hex'),

  /* stream domain names */
  domains:{
    vidplays: [
      "1.1.1.1",
      "1.1.1.1",
      "1.1.1.1",
      "1.1.1.1"
    ],
    aniwatch:[
      "1.1.1.1",
      "1.1.1.1",
      "1.1.1.1"
    ]
  },

  getsource_cache:"",

  /* init constant strings & register protocol */
  playerInjectString:"",
  youtubeInjectString:"",
  init(){
    intercept.playerInjectString=common.readfile(common.injectPath("view_player.html"));
    intercept.youtubeInjectString=common.readfile(common.injectPath("yt.html"));
    protocol.handle('https', intercept.handler);
    intercept.init_server_vars();
  },

  /* check for update */
  async init_server_vars(){
    let f=await net.fetch(
      "https://raw.githubusercontent.com/Apfelchorle/AnesaTV/main/server.json?"+((new Date()).getTime()),
      {
        method: "GET",
        bypassCustomProtocolHandlers: false
      }
    );
    try{
      let body=await f.text();
      let d=JSON.parse(body);
      if (intercept.domains.vidplays.indexOf(d.stream_domain)==-1){
        intercept.domains.vidplays.push(d.stream_domain);
      }
      if (intercept.domains.vidplays.indexOf(d.stream_domain1)==-1){
        intercept.domains.vidplays.push(d.stream_domain1);
      }
      if (intercept.domains.vidplays.indexOf(d.stream_domain2)==-1){
        intercept.domains.vidplays.push(d.stream_domain2);
      }
    }catch(e){}
  },

  /* check and modify for origin and referer */
  checkOriginHeaders(h){
    if (h.has('Referer')){
      h.delete('Referer');
    }
    if (h.has('Origin')){
      h.delete('Origin');
    }
    if (h.has('X-Ref-Prox')){
      h.set('Referer',h.get('X-Ref-Prox'));
      h.delete('X-Ref-Prox');
    }
    if (h.has('X-Org-Prox')){
      h.set('Origin',h.get('X-Org-Prox'));
      h.delete('X-Org-Prox');
    }
  },

  /* check and modify proxy headers */
  checkHeaders(h){
    let body=null;

    if (h.has('X-Cookie')){
      h.set('Cookie',h.get('X-Cookie'));
      h.delete('X-Cookie');
    }

    if (h.has('X-NoH-Proxy')){
      h.delete('Host');
      h.delete('Origin');
      h.delete('Referer');
      h.delete('X-NoH-Proxy');
      if (h.has('X-Org-Prox')){
        h.set('Origin',h.get('X-Org-Prox'));
        h.set('Referer',h.get('X-Org-Prox'));
      }
      h.delete('X-Org-Prox');
      h.delete('X-Ref-Prox');
      return null;
    }

    h.delete('Host');
    if (h.has('Post-Body')){
      body=decodeURIComponent(h.get('Post-Body'));
      h.delete('Post-Body');
    }
    intercept.checkOriginHeaders(h);
    return body;
  },

  /* check stream identification headers */
  checkStream(h){
    if (h.has("X-Stream-Prox")){
      var hostStream=h.get("X-Stream-Prox");
      h.delete("X-Stream-Prox");
      return hostStream+"";
    }
    return false;
  },

  /* return blocked response */
  fetchError(){
    return new Response(null, {status: 404});
  },

  /* Only these hosts may receive cookies/authorization from the renderer. */
  allowsCredentials(hostname){
    const host=String(hostname||'').toLowerCase();
    return host==='anilist.co'||host.endsWith('.anilist.co')||
      host==='myanimelist.net'||host.endsWith('.myanimelist.net');
  },

  /* Block loopback/private/link-local addresses in any literal form. */
  isBlockedAddress(host){
    host=String(host||'').toLowerCase();
    if (host.startsWith('[') && host.endsWith(']')) host=host.slice(1,-1);
    if (host==='localhost'||host.endsWith('.localhost')||host.endsWith('.local')) return true;
    const ipv4=host.match(/^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/);
    if (ipv4){
      const p=ipv4.slice(1).map(Number);
      if (p.some(function(n){ return n>255; })) return true;
      if (p[0]===0||p[0]===10||p[0]===127) return true;
      if (p[0]===169&&p[1]===254) return true;
      if (p[0]===192&&p[1]===168) return true;
      if (p[0]===172&&p[1]>=16&&p[1]<=31) return true;
      if (p[0]===100&&p[1]>=64&&p[1]<=127) return true;
      return false;
    }
    if (host.includes(':')){
      if (host.startsWith('::')) return true;
      if (/^f[cd][0-9a-f]{2}:/.test(host)) return true;
      if (/^fe[89ab][0-9a-f]:/.test(host)) return true;
      if (/^2002:/.test(host)) return true;
      if (/^64:ff9b::/.test(host)) return true;
    }
    return false;
  },

  /* SSRF guard for the renderer-driven /__proxy/ endpoint. */
  isBlockedTarget(target){
    if (!target || (target.protocol!=='http:' && target.protocol!=='https:')) return true;
    return intercept.isBlockedAddress(target.hostname);
  },

  /* Literal + resolved-address check before fetching a target. */
  async checkTarget(target){
    if (intercept.isBlockedTarget(target)) return false;
    let host=target.hostname.toLowerCase();
    if (host.startsWith('[') && host.endsWith(']')) host=host.slice(1,-1);
    if (require('net').isIP(host)) return true;
    try{
      const addresses=await dns.promises.lookup(host,{all:true,verbatim:true});
      if (!addresses.length) return false;
      for (const entry of addresses){
        if (intercept.isBlockedAddress(entry.address)) return false;
      }
      return true;
    }catch(e){
      return false;
    }
  },

  /* generic fetch */
  async fetchNormal(req){
    return net.fetch(req,{ bypassCustomProtocolHandlers:true} );
  },

  async fetchUrl(url, req, method, body, hop){
    hop=hop||0;
    if (hop>5){
      throw new Error("Too many redirects");
    }
    const target=new URL(url);
    if (!(await intercept.checkTarget(target))){
      throw new Error("Blocked proxy target");
    }
    req.headers.set('X-Bypass-Req',intercept.bypassToken);
    const res=await net.fetch(url,{
      method: method?method:req.method,
      headers: req.headers,
      body: body?body:req.body,
      duplex: 'half',
      redirect: 'manual',
      bypassCustomProtocolHandlers: false
    });
    if ([301,302,303,307,308].indexOf(res.status)>-1){
      const location=res.headers.get('location');
      if (location){
        let nextMethod=method?method:req.method;
        let nextBody=body;
        if (res.status===303 || ((res.status===301||res.status===302) && nextMethod!=='GET')){
          nextMethod='GET';
          nextBody=undefined;
        }
        return intercept.fetchUrl(
          new URL(location,url).toString(), req, nextMethod, nextBody, hop+1
        );
      }
    }
    return res;
  },

  /* fetch with injected string */
  async fetchInject(url, req, inject, bypass){
    req.headers.set('X-Bypass-Req','true');
    let f=await net.fetch(url, {
      method: req.method,
      headers: req.headers,
      body: req.body,
      duplex: 'half',
      bypassCustomProtocolHandlers: bypass?true:false
    });
    let body=await f.text();
    return new Response(body+inject, {
      status: f.status,
      headers: f.headers
    });
  },

  /* convert readable stream to string */
  async streamToString(stream) {
    const chunks = [];
    for await (const chunk of stream) {
      chunks.push(Buffer.from(chunk));
    }
    return Buffer.concat(chunks).toString("utf-8");
  },

  /* Backend Http Client */
  async fetchStream(req){
    return new Promise(async function(resolvCallback, rejectCallback) {
      var hdr={
        'User-Agent':common.UAG
      };
      req.headers.delete('User-Agent');
      for (const pair of req.headers.entries()) {
        hdr[pair[0]]=pair[1];
      }
      let opt={
        method: req.method,
        url: req.url,
        headers: hdr,
        maxRedirects: 0,
        validateStatus: function(status){ return status>=200 && status<400; }
      };
      if (req.body){
        opt.data=await intercept.streamToString(req.body);
      }
      instance.request(opt).then(function(res) {
        var rs = new stream.PassThrough();
        res.data.pipe(rs);
        resolvCallback(
          new Response(rs, {
            status: res.status,
            headers: res.headers
          })
        );
      }).catch(function(err) {
        rejectCallback();
      });
    });
  },

  /* HTTP Request Habdler */
  async handler(req){
    try{
      /* Bypass request (internal only - the marker is a random secret) */
      if (req.headers.get("X-Bypass-Req")===intercept.bypassToken){
        req.headers.delete("X-Bypass-Req");
        return intercept.fetchStream(req);
      }
      req.headers.delete("X-Bypass-Req");

      /* Non-ByPass requests */
      const url = new URL(req.url);
      const hostStream=intercept.checkStream(req.headers);
      const appHost=common.dns[common.main.vars.sd];
      const isAppHost=(url.hostname===appHost);

      /* Main View */
      if (url.pathname.startsWith("/__view/")) {
        if (!isAppHost) return intercept.fetchError();
        var p = url.pathname.substring(8);
        p = p.split('?')[0];
        p = p.split('#')[0];
        return net.fetch(common.viewRequest(p));
      }

      else if (url.pathname.startsWith('/__cache_subtitle')){
        if (url.pathname.startsWith('/__cache_subtitle/clear')){
          intercept.getsource_cache="";
          console.log("CLEAR CACHE SUBTITLE = "+url);
          return new Response("OK", {
            status: 200
          });  
        }
        console.log("GET CACHE SUBTITLE = "+url);
          return new Response(intercept.getsource_cache, {
            status: 200
          });
      }

      /* UI Player */
      else if (url.pathname.startsWith("/__ui/")) {
        if (!isAppHost) return intercept.fetchError();
        var p = url.pathname.substring(6);
        p = p.split('?')[0];
        p = p.split('#')[0];
        return net.fetch(common.uiRequest(p));
      }

      /* Redirect Script */
      else if (url.pathname.startsWith("/__REDIRECT")) {
        if (!isAppHost) return intercept.fetchError();
        console.log("DO REDIRECT: "+url);
        return net.fetch(common.injectRequest("redirect.html"));
      }

      /* Torrent stream proxy: keeps loopback playback same-origin over https */
      else if (url.pathname.startsWith("/__torrentstream/")) {
        if (!isAppHost) return intercept.fetchError();
        let target;
        try {
          target = new URL(url.searchParams.get("url") || "");
        } catch (error) {
          return intercept.fetchError();
        }
        const loopback = target.protocol === "http:" && (
          target.hostname === "127.0.0.1" ||
          target.hostname === "localhost" ||
          target.hostname === "[::1]" ||
          target.hostname === "::1"
        );
        if (!loopback) return intercept.fetchError();
        const headers = new Headers(req.headers);
        headers.delete("host");
        return await net.fetch(target.toString(), {
          method: req.method,
          headers: headers,
          body: req.body,
          duplex: 'half',
          bypassCustomProtocolHandlers: true
        });
      }

      /* Proxy Request */
      else if (url.pathname.startsWith("/__proxy/")) {
        if (!isAppHost) return intercept.fetchError();
        const dest = (req.headers.get("sec-fetch-dest") || "").toLowerCase();
        if (dest === "document" || dest === "iframe" || dest === "frame") {
          return intercept.fetchError();
        }
        var realurl = req.url.substring(req.url.indexOf('/__proxy/')+9);
        let target;
        try {
          target = new URL(realurl);
        } catch (error) {
          return intercept.fetchError();
        }
        if (!(await intercept.checkTarget(target))) {
          console.warn("[proxy] blocked target:", target.hostname);
          return intercept.fetchError();
        }
        let h=req.headers;
        if (!intercept.allowsCredentials(target.hostname)) {
          h.delete('X-Cookie');
          h.delete('Cookie');
          h.delete('Authorization');
        }
        let body=intercept.checkHeaders(h);
        let method=req.method;

        /* kaas post */
        if (h.has('X-Post-Prox')){
          h.set('Content-Type',h.get('X-Post-Prox'))
          h.delete('Post-Body');
          realurl=realurl.substring(0,realurl.indexOf('?'));
          body=decodeURIComponent(url.search.substring(1));
          method='POST';
        }
        h.delete('Host');

        /* fetch proxy */
        return intercept.fetchUrl(realurl,req,method,body);
      }

      /* custom source domain name */
      else if (url.hostname==common.main.dns()){
        if (common.main.vars.sd_domain){
          var nurl=req.url.replace('://'+common.main.dns(),'://'+common.main.vars.sd_domain);
          req.headers.delete('Host');
          return intercept.fetchUrl(nurl,req);
        }
        return intercept.fetchStream(req);
      }

      /* Streamings */
      else if (url.hostname.includes("1.1.1.1")){
        req.headers.set('Referer','https://1.1.1.1/');
        return intercept.fetchStream(req);
      }
      else if(hostStream){
        if (common.main.vars.sd>2){
          /* Other streaming */
          var h=hostStream.split(".");
          var host2=h[h.length-2]+"."+h[h.length-1];
          if (common.main.vars.sd==8){
            // no set origin & referer
            // req.headers.set('Referer','https://'+common.dns[5]+'/');
            // req.headers.set('Origin','https://'+common.dns[5]);
            req.headers.delete('Referer');
            req.headers.delete('Origin');
          }
          else if (common.main.vars.sd==3||common.main.vars.sd==4){
            req.headers.set('Referer','https://1.1.1.1/');
            req.headers.set('Origin','https://1.1.1.1');
          }
          else if (common.main.vars.sd==5){
            req.headers.set('Referer','https://'+common.dns[5]+'/');
            req.headers.set('Origin','https://'+common.dns[5]);
          }
          else{
            if (req.headers.has("X-Dash-Prox")){
              req.headers.delete('X-Dash-Prox');
              req.headers.delete('Referer');
              req.headers.set('Origin','https://'+host2);
            }
            else{
              req.headers.set('Referer','https://'+host2+'/');
              req.headers.set('Origin','https://'+host2);
            }
          }
        }
        return intercept.fetchStream(req);
      }

      /* Youtube */
      else if (req.url.startsWith("https://www.youtube.com/embed/")||req.url.startsWith("https://www.youtube-nocookie.com/embed/")){
        return intercept.fetchInject(req.url, req, intercept.youtubeInjectString, true);
      }
      else if (url.hostname.includes("youtube.com")||url.hostname.includes("youtube-nocookie.com")||url.hostname.includes("googlevideo.com")){
        let accept=req.headers.get("accept");
        if (accept!=null && (accept.includes("text/css")||accept.includes(
            "image/"))){
          return intercept.fetchError();
        }
        if (req.url.endsWith("/endscreen.js")||
          req.url.endsWith("/captions.js")||
          req.url.endsWith("/embed.js")||
          req.url.includes("/log_event?alt=json")||
          req.url.includes(".com/ptracking")||
          req.url.includes(".com/api/stats/")){
          return intercept.fetchError();
        }
        return intercept.fetchNormal(req);
      }

      /* Aniwatch stream meta fetcher */
      else if (intercept.domains.aniwatch.indexOf(url.host)>-1){
        var accept=req.headers.get("Accept");
        if (accept && (accept.startsWith("text/css"))) { /*||accept.startsWith("image/"))){*/
          return intercept.fetchError();
        }
        if (url.pathname.indexOf('/embed-')>-1){
          req.headers.set("Referer","https://1.1.1.1/");
        }
        if (url.pathname.indexOf('/getSources')>-1){
          console.log("SOURCES = "+url);
          
          let f=intercept.fetchNormal(req);
          let body=await (await f).text();
          console.log(body);
          intercept.getsource_cache=body;
          console.log('CACHE: '+intercept.getsource_cache);
          // return new Response(body, {
          //   status: f.status,
          //   headers: f.headers
          // });
          return intercept.fetchNormal(req);
        }
        
        return intercept.fetchStream(req);
      }

      /* Vidplay stream meta fetcher */
      else if (intercept.domains.vidplays.indexOf(url.host)>-1){
        var accept=req.headers.get("accept");
        /* Injector */
        if (accept && accept.startsWith("text/html") && !url.pathname.startsWith("/assets/megaf/min/all.js")){
          return intercept.fetchInject(req.url, req, intercept.playerInjectString);
        }
        else{
          req.headers.set('Origin','https://'+url.hostname);
          req.headers.set('Referer','https://'+url.hostname+'/');
          let f=intercept.fetchStream(req);

          /* Modify embed.js to get rc4 keys */
          if (url.pathname.startsWith("/assets/megaf/min/all.js")){
            console.log("IS VIDSTREAM EMBED: "+url);

            let body=await (await f).text();
            // body=body.replace(
            //   'function _(){',
            //   'function _()  {'
            // );
            // body=body.replace(
            //   'function _(){',
            //   'function _(){ try{console.log(arguments);if (!("__QKEYS" in window)) window.__QKEYS=[]; window.__QKEYS.push(arguments[0]);}catch(e){} '
            // );

            body=body.replace(
              "function _0x64802e(_0x5cf48e,_0x2c4055){",
              "function _0x64802e(_0x5cf48e,_0x2c4055){"+
                'try{console.warn(_0x5cf48e);if (!("__QKEYS" in window)) window.__QKEYS=[]; window.__QKEYS.push(_0x5cf48e);}catch(e){}'
            );

            // console.log(body);
            
            return new Response(body, {
              status: f.status,
              headers: f.headers
            });
          }

          /* Old unused mediainfo trap */
          // if (url.pathname.startsWith("/mediainfo")){
          //   let body=await (await f).text();
          //   common.execJs("__M3U8CB("+body+");");
          //   return intercept.fetchError();
          // }
          return f;
        }
      }

      else if (url.hostname.includes("fonts.gstatic.com")||url.hostname.includes("fonts.googleapis.com")){
        return intercept.fetchStream(req);
      }

      /* Blacklisted */
      else if (url.hostname.includes("rosebudemphasizelesson.com")||
        url.hostname.includes("simplewebanalysis.com")||
        url.hostname.includes("addthis.com")||
        url.hostname.includes("amung.us")||
        url.hostname.includes("www.googletagmanager.com")||
        url.hostname.includes("megastatics.com")||
        url.hostname.includes("ontosocietyweary.com")||
        url.hostname.includes("doubleclick.net")||
        url.hostname.includes("ggpht.com")||
        url.hostname.includes("play.google.com")||
        url.hostname.includes("www.google.com")||
        url.hostname.includes("googleapis.com")||
        url.hostname.includes("nakedanalytics.net")||
        url.hostname.includes("precedelaxative.com")
      ){
        return intercept.fetchError();
      }

      /* Default */
      else {
        if (common.main.vars.sd==3||common.main.vars.sd==4){
          if (url.pathname.endsWith("/master.m3u8")) {
            var j={
              result:{sources:[{
                file:req.url
              }]}
            };
            common.execJs("__M3U8CB("+JSON.stringify(j)+");");
            return intercept.fetchError();
          }
        }
        return intercept.fetchStream(req);
      }
    }catch(e){
      console.log("LOG_ERR: "+e);
    }
    return intercept.fetchStream(req);
  }
};

module.exports = intercept;