// Shared behaviour for the design pages. Loaded in <head>, after the stylesheet.

// Pick the theme before first paint. A host page that already supplies the theme
// variables is left alone.
(function () {
  var r = document.documentElement;
  if (getComputedStyle(r).getPropertyValue('--foreground').trim()) return;
  var t = null;
  try { t = window.localStorage.getItem('hail-ir-doc-theme'); } catch (e) {}
  if (t !== 'dark' && t !== 'light') {
    t = window.matchMedia && window.matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light';
  }
  r.setAttribute('data-theme', t);
  r.setAttribute('data-standalone-theme', '1');
})();

// Deep-dive cards and the theme toggle. These need the page's elements.
function hailDocReady() {
  var detailsList = document.querySelectorAll('details.deep-dive');
  var expandBtn = document.getElementById('btn-expand-all');
  var collapseBtn = document.getElementById('btn-collapse-all');
  if (expandBtn) {
    expandBtn.addEventListener('click', function () {
      detailsList.forEach(function (d) { d.open = true; });
    });
  }
  if (collapseBtn) {
    collapseBtn.addEventListener('click', function () {
      detailsList.forEach(function (d) { d.open = false; });
    });
  }
  function openHashTarget() {
    var id = window.location.hash && window.location.hash.slice(1);
    if (!id) return;
    var el = document.getElementById(id);
    if (!el) return;
    if (el.tagName === 'DETAILS') {
      el.open = true;
    } else {
      var parentDetails = el.closest && el.closest('details.deep-dive');
      if (parentDetails) parentDetails.open = true;
    }
  }
  window.addEventListener('hashchange', openHashTarget);
  document.querySelectorAll('a[href^="#"]').forEach(function (a) {
    a.addEventListener('click', function () {
      var id = a.getAttribute('href').slice(1);
      var el = document.getElementById(id);
      if (!el) return;
      if (el.tagName === 'DETAILS') {
        el.open = true;
      } else {
        var parentDetails = el.closest && el.closest('details.deep-dive');
        if (parentDetails) parentDetails.open = true;
      }
    });
  });
  openHashTarget();

  // Theme toggle: respects OS preference + localStorage in standalone mode,
  // and inherits host theme when embedded until explicitly toggled.
  var STORAGE_KEY = 'hail-ir-doc-theme';
  var rootEl = document.documentElement;
  var themeBtn = document.getElementById('btn-theme-toggle');
  var moonIcon = document.getElementById('theme-icon-moon');
  var sunIcon = document.getElementById('theme-icon-sun');
  var themeLabel = document.getElementById('theme-toggle-label');
  var mql = window.matchMedia && window.matchMedia('(prefers-color-scheme: dark)');

  function readSavedTheme() {
    try {
      var v = window.localStorage.getItem(STORAGE_KEY);
      return v === 'dark' || v === 'light' ? v : null;
    } catch (e) {
      return null;
    }
  }

  function saveTheme(theme) {
    try {
      window.localStorage.setItem(STORAGE_KEY, theme);
    } catch (e) {}
  }

  function isCurrentlyDark() {
    var explicit = rootEl.getAttribute('data-theme');
    if (explicit === 'dark') return true;
    if (explicit === 'light') return false;
    var fg = getComputedStyle(document.body).color || '';
    var m = fg.match(/\d+/g);
    if (m && m.length >= 3) {
      var lum = 0.299 * Number(m[0]) + 0.587 * Number(m[1]) + 0.114 * Number(m[2]);
      return lum > 140;
    }
    return !!(mql && mql.matches);
  }

  function syncThemeButton() {
    if (!themeBtn) return;
    var dark = isCurrentlyDark();
    themeBtn.setAttribute('aria-pressed', dark ? 'true' : 'false');
    if (moonIcon) moonIcon.style.display = dark ? 'none' : 'inline-block';
    if (sunIcon) sunIcon.style.display = dark ? 'inline-block' : 'none';
    if (themeLabel) themeLabel.textContent = dark ? 'Light mode' : 'Dark mode';
  }

  var isStandalone = rootEl.getAttribute('data-standalone-theme') === '1';
  if (isStandalone && mql && mql.addEventListener) {
    mql.addEventListener('change', function (ev) {
      if (!readSavedTheme()) {
        rootEl.setAttribute('data-theme', ev.matches ? 'dark' : 'light');
        syncThemeButton();
      }
    });
  }
  syncThemeButton();

  if (themeBtn) {
    themeBtn.addEventListener('click', function () {
      var next = isCurrentlyDark() ? 'light' : 'dark';
      rootEl.setAttribute('data-theme', next);
      if (isStandalone) saveTheme(next);
      syncThemeButton();
    });
  }
}

if (document.readyState === 'loading') {
  document.addEventListener('DOMContentLoaded', hailDocReady);
} else {
  hailDocReady();
}
