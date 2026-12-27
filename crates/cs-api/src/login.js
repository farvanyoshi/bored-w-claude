(function (origin, user, password) {
  try {
    if (window.location.origin !== origin) return 'moved';
    var proto = window.HTMLInputElement.prototype;
    var setter = Object.getOwnPropertyDescriptor(proto, 'value').set;
    function hint(e) { return (e.getAttribute('autocomplete') || '').toLowerCase().split(/\s+/); }
    function type(e) { return (e.getAttribute('type') || 'text').toLowerCase(); }
    function usable(e) {
      if (e.disabled || e.readOnly) return false;
      var box = e.getBoundingClientRect(), style = getComputedStyle(e);
      return box.width > 1 && box.height > 1 && style.visibility !== 'hidden' && style.opacity !== '0';
    }
    function nameLike(e) { return /^(text|email|tel)$/.test(type(e)); }
    function put(e, value) {
      e.focus();
      setter.call(e, value);
      e.dispatchEvent(new Event('input', { bubbles: true }));
      e.dispatchEvent(new Event('change', { bubbles: true }));
    }
    var inputs = Array.prototype.filter.call(document.querySelectorAll('input'), usable);
    var secrets = inputs.filter(function (e) {
      return type(e) === 'password' && hint(e).indexOf('new-password') < 0;
    });
    var focused = document.activeElement;
    var secret = secrets.filter(function (e) { return focused && e.form && e.form === focused.form; })[0] ||
      secrets.filter(function (e) { return hint(e).indexOf('current-password') >= 0; })[0] ||
      secrets[0];
    if (!secret) {
      var first = inputs.filter(function (e) { return nameLike(e) && hint(e).indexOf('username') >= 0; })[0];
      if (!first || !user) return 'nothing';
      put(first, user);
      return 'user';
    }
    var before = inputs.slice(0, inputs.indexOf(secret)).filter(function (e) {
      return nameLike(e) && e.form === secret.form;
    });
    var name = before.filter(function (e) { return hint(e).indexOf('username') >= 0; }).pop() || before.pop();
    if (name && user) put(name, user);
    // (the page's handlers ran: the field may now be shown as text)
    if (type(secret) !== 'password') return 'nothing';
    put(secret, password);
    return 'filled';
  } catch (e) {
    return 'nothing';
  }
})
