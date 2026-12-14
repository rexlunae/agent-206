// Default focus and default actions for every window of the app (spec GW-013 –
// GW-016). Installed once per window by `keyboard::use_defaults`; installing it
// again does nothing.
//
// - A dialog that opens puts focus in its first field, or on its default
//   action when it has no field, never on the close button in its header.
// - A field marked `autofocus` that appears while nothing has focus takes it,
//   which is how a page names its first field. A dialog's next step, which
//   replaces its fields, puts focus in its first new field.
// - Enter in a one-line field of a dialog runs the dialog's default action:
//   the button marked `data-a206-default-action`, otherwise its only primary
//   button (the footer's, when the footer has one). A group of controls on a
//   page marked `data-a206-default-scope` works the same way, and may also
//   default to its only button. A disabled or busy action does nothing, so
//   Enter can never send what the button would refuse.
// - Escape closing a dialog is the native dialog's cancel event, which the
//   dialog turns into its Cancel (fc-dioxus `Dialog::onclose`).
//
// A field that handles Enter itself prevents the event's default or sits inside
// an element marked `data-a206-enter="own"`; a field in a `<form>` is left to
// the form's own submission. A field grouped with other buttons than the
// default action (a sub-form) runs nothing unless its group is marked as a
// scope of its own.
(() => {
  if (window.__a206KeyboardDefaults) return;
  window.__a206KeyboardDefaults = true;

  const TEXT_TYPES = new Set(["text", "password", "email", "search", "url", "tel", "number"]);
  const FIELD = [
    "input:not([type=hidden]):not([type=checkbox]):not([type=radio]):not([type=button])"
      + ":not([type=submit]):not([type=reset]):not([type=file]):not([type=range])"
      + ":not([type=color]):not([disabled]):not([readonly])",
    "textarea:not([disabled]):not([readonly])",
    "select:not([disabled])",
  ].join(",");

  const visible = node => node.getClientRects().length > 0;
  // Where Enter looks for its action: a dialog, or a group of controls on a
  // page marked `data-a206-default-scope`.
  const SCOPE = "dialog, [data-a206-default-scope]";
  // Elements of this scope, not of a scope nested in it.
  const own = (scope, selector, nested = SCOPE) =>
    [...scope.querySelectorAll(selector)].filter(node => node.parentElement.closest(nested) === scope);
  const usable = button =>
    !button.disabled && button.getAttribute("aria-disabled") !== "true"
      && button.getAttribute("aria-busy") !== "true" && visible(button);

  // The button Enter presses in this scope, if it has exactly one: the one
  // marked, else the only primary button (the footer's, when a dialog's
  // footer has one), else in a page group its only button.
  function defaultAction(scope) {
    const one = nodes => nodes.length === 1 ? nodes[0] : null;
    const marked = own(scope, "[data-a206-default-action]").filter(visible);
    if (marked.length) return one(marked);
    const footer = own(scope, ".fc-dialog__footer .fc-btn--primary").filter(visible);
    const primary = footer.length ? footer : own(scope, ".fc-btn--primary").filter(visible);
    if (primary.length || scope instanceof HTMLDialogElement) return one(primary);
    return one(own(scope, "button").filter(visible));
  }

  function focusDefault(dialog) {
    const active = document.activeElement;
    // Something inside already took focus on purpose (a field's own autofocus).
    if (active && active !== dialog && dialog.contains(active)
        && !active.matches(".fc-dialog__close, .fc-dialog__body")) return;
    const target = own(dialog, "[autofocus]", "dialog").find(visible)
      ?? own(dialog, FIELD, "dialog").find(visible)
      ?? [defaultAction(dialog)].find(button => button && usable(button));
    target?.focus({ preventScroll: true });
  }

  // Nothing the user chose has focus: the page itself, or a container the app
  // focused only so its key shortcuts work (the workspace frame, tabindex -1).
  const unfocused = () => {
    const active = document.activeElement;
    return !active || active === document.body
      || (active.getAttribute("tabindex") === "-1"
        && !active.matches("input, textarea, select, button, a[href], [contenteditable]"));
  };

  // The fields each dialog has shown, so a step that replaces all of them is
  // told from a form that adds one.
  const seen = new WeakSet();
  const fieldsOf = dialog => own(dialog, FIELD, "dialog").filter(visible);

  function opened(dialog) {
    // After the dialog's own focusing steps, which pick its first focusable
    // element: the close button.
    queueMicrotask(() => {
      if (!dialog.open) return;
      focusDefault(dialog);
      for (const field of fieldsOf(dialog)) seen.add(field);
    });
  }

  // An open dialog whose content changed: a step flow's next step brings only
  // fields it has not shown, and its first one takes focus unless a field has
  // it; focus left on nothing (the focused element went away) goes back to the
  // dialog's default.
  function changed(dialog) {
    const fields = fieldsOf(dialog);
    const fresh = fields.length > 0 && fields.every(field => !seen.has(field));
    for (const field of fields) seen.add(field);
    const active = document.activeElement;
    const typing = active && dialog.contains(active) && active.matches(FIELD);
    if (fresh && !typing) fields[0].focus({ preventScroll: true });
    else if (unfocused()) focusDefault(dialog);
  }

  new MutationObserver(records => {
    const touched = new Set();
    for (const record of records) {
      if (record.type === "attributes") {
        const node = record.target;
        if (node instanceof HTMLDialogElement && node.open && record.oldValue === null) opened(node);
        continue;
      }
      const around = record.target instanceof Element ? record.target.closest("dialog") : null;
      if (around && around.open) touched.add(around);
      for (const node of record.addedNodes) {
        if (!(node instanceof Element)) continue;
        for (const dialog of [node, ...node.querySelectorAll("dialog")]) {
          if (dialog instanceof HTMLDialogElement && dialog.open) opened(dialog);
        }
        // A page names the field to start in with `autofocus`; it takes focus
        // when it appears while nothing has it.
        const field = [node, ...node.querySelectorAll("[autofocus]")]
          .find(el => el.hasAttribute("autofocus") && visible(el));
        if (field && !field.closest("dialog") && unfocused()) field.focus({ preventScroll: true });
      }
    }
    for (const dialog of touched) queueMicrotask(() => { if (dialog.open) changed(dialog); });
  }).observe(document.documentElement, {
    subtree: true, childList: true, attributes: true, attributeFilter: ["open"], attributeOldValue: true,
  });

  // Buttons beside a field that are not actions on what it holds: ones that
  // open a chooser or menu, icon-only ones (dismiss, clear) and a dialog's close.
  const auxiliary = button => button.hasAttribute("aria-haspopup")
    || button.matches(".fc-dialog__close")
    || (button.hasAttribute("aria-label") && !button.textContent.trim());

  // The scope's default action, if `field` belongs to it. A field inside a
  // smaller group with buttons of its own (a row with its Add button, a
  // sub-form) belongs to that group: unless the group contains the scope's
  // action, Enter there runs nothing rather than the wrong form's action.
  // Mark such a group `data-a206-default-scope` to give it its own.
  // Whether `button` belongs with other one-line fields than `field`: the
  // nearest element around it that holds such fields leaves `field` out (it
  // is another field's row).
  const isText = node => node instanceof HTMLInputElement && TEXT_TYPES.has(node.type);
  function elsewhere(button, field) {
    for (let node = button.parentElement; node; node = node.parentElement) {
      if ([...node.querySelectorAll("input")].some(isText)) return !node.contains(field);
    }
    return false;
  }

  function actionFor(field, scope) {
    const button = defaultAction(scope);
    if (!button) return null;
    for (let node = field.parentElement; node && node !== scope; node = node.parentElement) {
      const buttons = [...node.querySelectorAll("button")]
        .filter(b => b.closest(SCOPE) === scope && visible(b) && !auxiliary(b) && !elsewhere(b, field));
      if (buttons.length) return buttons.includes(button) ? button : null;
    }
    return button;
  }

  document.addEventListener("keydown", event => {
    if (event.key !== "Enter" || event.defaultPrevented || event.isComposing || event.keyCode === 229) return;
    if (event.shiftKey || event.altKey || event.ctrlKey || event.metaKey) return;
    const field = event.target;
    // `type` reads "text" for a field without one.
    if (!isText(field)) return;
    if (field.form || field.closest("[data-a206-enter=own], [role=grid]")) return;
    // An open suggestion list owns Enter: it picks the suggestion.
    if (field.getAttribute("aria-expanded") === "true" || field.getAttribute("aria-activedescendant")) return;
    const scope = field.closest(SCOPE);
    if (!scope || (scope instanceof HTMLDialogElement && !scope.open)) return;
    const button = actionFor(field, scope);
    if (!button) return;
    event.preventDefault();
    if (usable(button)) button.click();
  });
})();
