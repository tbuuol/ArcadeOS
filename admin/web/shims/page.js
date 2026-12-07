/* Der Seiten-Pass (viewer.rs), von content.rs als erstes Skript in eine App-Seite gesetzt, die mit Betrachter-Ticket
   gerahmt wird. Die eigenen Aufrufe der Seite an /r/ dieser Arcade (fetch und XMLHttpRequest) tragen ihn als
   Kopfzeile X-Arcade-Page - wie arcade-v1: nie ueber den Referer, den Browser kuerzen und jede Website erfinden kann.
   Andere Websites koennen die Kopfzeile weder lesen noch setzen. */
(function () {
  'use strict';
  var pass = '__PASS__', here;
  try { here = new URL(location.href).origin; } catch (e) { return; }
  function ours(u) {
    try { var x = new URL(String(u), location.href); return x.origin === here && x.pathname.indexOf('/r/') === 0; } catch (e) { return false; }
  }
  var f = window.fetch;
  if (f) {
    window.fetch = function (input, init) {
      var url = input && typeof input === 'object' && 'url' in input ? input.url : input;
      if (!ours(url)) return f.apply(window, arguments);
      var req = new Request(input, init);
      req.headers.set('X-Arcade-Page', pass);
      return f.call(window, req);
    };
  }
  var X = window.XMLHttpRequest && window.XMLHttpRequest.prototype;
  if (X) {
    var open = X.open, send = X.send;
    X.open = function (method, url) { this._arcadePage = ours(url); return open.apply(this, arguments); };
    X.send = function () {
      if (this._arcadePage) { try { this.setRequestHeader('X-Arcade-Page', pass); } catch (e) { /* nicht geoeffnet */ } }
      return send.apply(this, arguments);
    };
  }
})();
