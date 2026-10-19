(function () {
  'use strict';
  var doc = document;

  function copyText(text) {
    if (navigator.clipboard && window.isSecureContext) {
      return navigator.clipboard.writeText(text);
    }
    return new Promise(function (resolve, reject) {
      var ta = doc.createElement('textarea');
      ta.value = text; ta.setAttribute('readonly', '');
      ta.style.position = 'fixed'; ta.style.opacity = '0';
      doc.body.appendChild(ta); ta.select();
      try { doc.execCommand('copy') ? resolve() : reject(); } catch (e) { reject(e); }
      doc.body.removeChild(ta);
    });
  }

  function flash(btn, ok) {
    var old = btn.getAttribute('data-label') || btn.textContent;
    btn.setAttribute('data-label', old);
    btn.textContent = ok ? 'Copied' : 'Press Ctrl+C';
    btn.classList.toggle('done', ok);
    setTimeout(function () { btn.textContent = old; btn.classList.remove('done'); }, 1600);
  }

  function wireCopy(btn, getText) {
    btn.addEventListener('click', function () {
      copyText(getText()).then(function () { flash(btn, true); }, function () { flash(btn, false); });
    });
  }

  // Explicit copy buttons: <button class="copy" data-copy-target="id">
  doc.querySelectorAll('button.copy[data-copy-target]').forEach(function (btn) {
    wireCopy(btn, function () {
      var el = doc.getElementById(btn.getAttribute('data-copy-target'));
      return el ? el.textContent.trim() : '';
    });
  });

  // Auto copy buttons on docs code blocks.
  doc.querySelectorAll('.prose pre.code').forEach(function (pre) {
    var wrap = doc.createElement('div');
    wrap.className = 'cw';
    pre.parentNode.insertBefore(wrap, pre);
    wrap.appendChild(pre);
    var btn = doc.createElement('button');
    btn.type = 'button'; btn.className = 'copy'; btn.textContent = 'Copy';
    btn.setAttribute('aria-label', 'Copy code to clipboard');
    wrap.appendChild(btn);
    wireCopy(btn, function () {
      // strip leading "$ " prompts from copied shell lines
      return pre.textContent.replace(/^\$ /gm, '').trim();
    });
  });

  // Tabs (progressive enhancement; without JS all panels are visible).
  doc.querySelectorAll('[data-tabs]').forEach(function (root, n) {
    var tabs = Array.prototype.slice.call(root.querySelectorAll('[role="tab"]'));
    var panels = Array.prototype.slice.call(root.querySelectorAll('[role="tabpanel"]'));
    if (!tabs.length || tabs.length !== panels.length) return;
    function select(i, focus) {
      tabs.forEach(function (t, j) {
        var on = i === j;
        t.setAttribute('aria-selected', on ? 'true' : 'false');
        t.tabIndex = on ? 0 : -1;
        panels[j].hidden = !on;
      });
      if (focus) tabs[i].focus();
    }
    tabs.forEach(function (t, i) {
      t.id = t.id || 'tab-' + n + '-' + i;
      panels[i].setAttribute('aria-labelledby', t.id);
      t.addEventListener('click', function () { select(i); });
      t.addEventListener('keydown', function (e) {
        var k = e.key, j = null;
        if (k === 'ArrowRight') j = (i + 1) % tabs.length;
        else if (k === 'ArrowLeft') j = (i - 1 + tabs.length) % tabs.length;
        else if (k === 'Home') j = 0;
        else if (k === 'End') j = tabs.length - 1;
        if (j !== null) { e.preventDefault(); select(j, true); }
      });
    });
    select(0);
  });

  // Reveal on scroll (restrained; skipped for reduced motion / no IO).
  var reduce = window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches;
  var items = doc.querySelectorAll('.reveal');
  if (!('IntersectionObserver' in window) || reduce) {
    items.forEach(function (el) { el.classList.add('in'); });
  } else {
    var io = new IntersectionObserver(function (entries) {
      entries.forEach(function (e) {
        if (e.isIntersecting) { e.target.classList.add('in'); io.unobserve(e.target); }
      });
    }, { rootMargin: '0px 0px -8% 0px' });
    items.forEach(function (el) { io.observe(el); });
  }
})();
