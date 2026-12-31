/// Recursive Shadow DOM & same-origin iframe piercing `querySelectorDeep(root, sel)` helper.
/// Runs `root.querySelector(sel)` first (preserving native `SyntaxError` on invalid selectors),
/// then BFS-traverses open `el.shadowRoot` and accessible same-origin `iframe`/`frame`
/// `contentDocument` trees (safely ignoring cross-origin `SecurityError`).
pub(crate) const DEEP_QUERY_SELECTOR_JS: &str = r#"function querySelectorDeep(root, sel) {
  if (!root || typeof root.querySelector !== 'function') return null;
  querySelectorDeep.lastSkippedCrossOriginFrames = 0;
  const direct = root.querySelector(sel);
  if (direct) return direct;
  const queue = [];
  const seen = typeof Set === 'function' ? new Set([root]) : null;
  const enqueue = (node) => {
    if (!node) return;
    if (seen) {
      if (seen.has(node)) return;
      seen.add(node);
    }
    queue.push(node);
  };
  const scan = (r) => {
    if (!r || typeof r.querySelectorAll !== 'function') return;
    const all = r.querySelectorAll('*');
    for (let i = 0; i < all.length; i++) {
      const el = all[i];
      if (el.shadowRoot) enqueue(el.shadowRoot);
      const tag = (el.tagName || '').toUpperCase();
      if (tag === 'IFRAME' || tag === 'FRAME') {
        try {
          const doc = el.contentDocument;
          if (doc) enqueue(doc);
          else querySelectorDeep.lastSkippedCrossOriginFrames++;
        } catch (_) {
          querySelectorDeep.lastSkippedCrossOriginFrames++;
        }
      }
    }
  };
  scan(root);
  while (queue.length > 0) {
    const sub = queue.shift();
    let hit = null;
    try {
      hit = typeof sub.querySelector === 'function' ? sub.querySelector(sel) : null;
    } catch (_) {
      hit = null;
    }
    if (hit) return hit;
    scan(sub);
  }
  return null;
}"#;

/// Accumulates ancestor same-origin iframe offsets (including border & padding) so elements
/// inside nested iframes resolve to accurate top-level viewport coordinates.
pub(crate) const VIEWPORT_RECT_DEEP_JS: &str = r#"function isElementFullyInViewport(node, view) {
  if (!node || typeof node.getBoundingClientRect !== 'function') return false;
  const rect = node.getBoundingClientRect();
  if (!(rect.width > 0 && rect.height > 0)) return false;
  const vw = view && typeof view.innerWidth === 'number' ? view.innerWidth : 0;
  const vh = view && typeof view.innerHeight === 'number' ? view.innerHeight : 0;
  if (!(vw > 0 && vh > 0)) return false;
  if (rect.left < 0 || rect.top < 0 || rect.right > vw || rect.bottom > vh) return false;
  const doc = node.ownerDocument;
  let anc = node.parentElement;
  let guard = 0;
  while (anc && anc !== (doc && doc.body) && anc !== (doc && doc.documentElement) && guard < 32) {
    guard++;
    const cs = view && typeof view.getComputedStyle === 'function' ? view.getComputedStyle(anc) : null;
    if (cs && /(auto|scroll|clip|hidden)/.test((cs.overflowY || '') + ' ' + (cs.overflowX || ''))) {
      const ar = typeof anc.getBoundingClientRect === 'function' ? anc.getBoundingClientRect() : null;
      if (ar && ar.width > 0 && ar.height > 0) {
        if (rect.top < ar.top || rect.bottom > ar.bottom || rect.left < ar.left || rect.right > ar.right) {
          return false;
        }
      }
    }
    anc = anc.parentElement;
  }
  return true;
}
function scrollElementIntoViewDeep(node) {
  const el = (node && node.nodeType === 3) ? node.parentElement : node;
  if (!el) return;
  const frames = [];
  let win = el.ownerDocument && el.ownerDocument.defaultView;
  let depth = 0;
  while (win && win.parent && win !== win.parent && depth < 16) {
    let frame = null;
    try { frame = win.frameElement; } catch (_) { break; }
    if (!frame) break;
    frames.push(frame);
    win = win.parent;
    depth++;
  }
  for (let i = frames.length - 1; i >= 0; i--) {
    const fwin = frames[i].ownerDocument && frames[i].ownerDocument.defaultView;
    if (!isElementFullyInViewport(frames[i], fwin) && typeof frames[i].scrollIntoView === 'function') {
      try { frames[i].scrollIntoView({ block: 'center', inline: 'center' }); } catch (_) {}
    }
  }
  const elWin = (el.ownerDocument && el.ownerDocument.defaultView) || window;
  if (!isElementFullyInViewport(el, elWin) && typeof el.scrollIntoView === 'function') {
    el.scrollIntoView({ block: 'center', inline: 'center' });
  }
}
function getViewportRectDeep(node) {
  const el = (node && node.nodeType === 3) ? node.parentElement : node;
  if (!el || typeof el.getBoundingClientRect !== 'function') {
    return { left: 0, top: 0, width: 0, height: 0 };
  }
  const r = el.getBoundingClientRect();
  let offX = 0;
  let offY = 0;
  let win = el.ownerDocument && el.ownerDocument.defaultView;
  let depth = 0;
  while (win && win.parent && win !== win.parent && depth < 16) {
    let frame = null;
    try { frame = win.frameElement; } catch (_) { break; }
    if (!frame || typeof frame.getBoundingClientRect !== 'function') break;
    const fr = frame.getBoundingClientRect();
    const fwin = frame.ownerDocument && frame.ownerDocument.defaultView;
    const cs = fwin && typeof fwin.getComputedStyle === 'function' ? fwin.getComputedStyle(frame) : null;
    const bl = cs ? (parseFloat(cs.borderLeftWidth) || 0) : 0;
    const bt = cs ? (parseFloat(cs.borderTopWidth) || 0) : 0;
    const pl = cs ? (parseFloat(cs.paddingLeft) || 0) : 0;
    const pt = cs ? (parseFloat(cs.paddingTop) || 0) : 0;
    offX += fr.left + bl + pl;
    offY += fr.top + bt + pt;
    win = win.parent;
    depth++;
  }
  return { left: r.left + offX, top: r.top + offY, width: r.width, height: r.height };
}"#;

/// Pierces open Shadow DOM and accessible same-origin `iframe`/`frame` documents from a viewport point.
pub(crate) const DEEP_ELEMENT_FROM_POINT_JS: &str = r#"function deepElementFromPoint(root, px, py) {
  if (!root || typeof root.elementFromPoint !== 'function') return null;
  let cx = px;
  let cy = py;
  let hit = root.elementFromPoint(cx, cy);
  let depth = 0;
  while (hit && depth < 16) {
    depth++;
    if (hit.shadowRoot && typeof hit.shadowRoot.elementFromPoint === 'function') {
      const inner = hit.shadowRoot.elementFromPoint(cx, cy);
      if (!inner || inner === hit) break;
      hit = inner;
      continue;
    }
    const tag = (hit.tagName || '').toUpperCase();
    if (tag === 'IFRAME' || tag === 'FRAME') {
      let doc = null;
      try { doc = hit.contentDocument; } catch (_) { doc = null; }
      if (!doc || typeof doc.elementFromPoint !== 'function') break;
      const fr = hit.getBoundingClientRect();
      const fwin = hit.ownerDocument && hit.ownerDocument.defaultView;
      const cs = fwin && typeof fwin.getComputedStyle === 'function' ? fwin.getComputedStyle(hit) : null;
      const bl = cs ? (parseFloat(cs.borderLeftWidth) || 0) : 0;
      const bt = cs ? (parseFloat(cs.borderTopWidth) || 0) : 0;
      const pl = cs ? (parseFloat(cs.paddingLeft) || 0) : 0;
      const pt = cs ? (parseFloat(cs.paddingTop) || 0) : 0;
      cx = cx - fr.left - bl - pl;
      cy = cy - fr.top - bt - pt;
      const inner = doc.elementFromPoint(cx, cy);
      if (!inner) break;
      hit = inner;
      continue;
    }
    break;
  }
  return hit ? { el: hit, x: cx, y: cy } : null;
}"#;

pub(crate) fn query_selector_deep_expr(selector_json: &str) -> String {
    format!(
        "(() => {{ {DEEP_QUERY_SELECTOR_JS} return querySelectorDeep(document, {selector_json}); }})()"
    )
}

pub(crate) const DOM_CLICK_ELEMENT_JS: &str = r#"function(x, y, buttonCode, clickCount) {
  const el = (this && this.nodeType === 3) ? this.parentElement : this;
  if (!el) return { found: false, reason: 'target element is null' };
  const doc = el.ownerDocument || document;
  const win = (doc && doc.defaultView) || window;
  if (typeof el.scrollIntoView === 'function') {
    const r = typeof el.getBoundingClientRect === 'function' ? el.getBoundingClientRect() : null;
    const vw = win && typeof win.innerWidth === 'number' ? win.innerWidth : 0;
    const vh = win && typeof win.innerHeight === 'number' ? win.innerHeight : 0;
    let inView = Boolean(r && r.width > 0 && r.height > 0 && vw > 0 && vh > 0 && r.left >= 0 && r.top >= 0 && r.right <= vw && r.bottom <= vh);
    if (inView) {
      let anc = el.parentElement;
      let guard = 0;
      while (anc && anc !== (doc && doc.body) && anc !== (doc && doc.documentElement) && guard < 32) {
        guard++;
        const cs = win && typeof win.getComputedStyle === 'function' ? win.getComputedStyle(anc) : null;
        if (cs && /(auto|scroll|clip|hidden)/.test((cs.overflowY || '') + ' ' + (cs.overflowX || ''))) {
          const ar = typeof anc.getBoundingClientRect === 'function' ? anc.getBoundingClientRect() : null;
          if (ar && ar.width > 0 && ar.height > 0 && (r.top < ar.top || r.bottom > ar.bottom || r.left < ar.left || r.right > ar.right)) {
            inView = false;
            break;
          }
        }
        anc = anc.parentElement;
      }
    }
    if (!inView) {
      el.scrollIntoView({ block: 'center', inline: 'center' });
    }
  }
  if (typeof el.focus === 'function') {
    try { el.focus(); } catch (_) {}
  }
  const count = Math.max(1, Number(clickCount) || 1);
  const btn = Number(buttonCode) || 0;
  const buttons = btn === 0 ? 1 : btn === 2 ? 2 : 4;
  const mkInit = (detail, curButtons) => ({
    bubbles: true,
    cancelable: true,
    composed: true,
    view: win,
    clientX: x,
    clientY: y,
    button: btn,
    buttons: curButtons,
    detail: detail,
  });
  const PE = win.PointerEvent || (typeof PointerEvent === 'function' ? PointerEvent : null);
  const ME = win.MouseEvent || MouseEvent;
  for (let i = 1; i <= count; i++) {
    if (typeof PE === 'function') {
      el.dispatchEvent(new PE('pointerdown', Object.assign({ pointerId: 1, pointerType: 'mouse', isPrimary: true }, mkInit(i, buttons))));
    }
    el.dispatchEvent(new ME('mousedown', mkInit(i, buttons)));
    if (typeof PE === 'function') {
      el.dispatchEvent(new PE('pointerup', Object.assign({ pointerId: 1, pointerType: 'mouse', isPrimary: true }, mkInit(i, 0))));
    }
    el.dispatchEvent(new ME('mouseup', mkInit(i, 0)));
    if (btn === 0) {
      if (typeof el.click === 'function') {
        el.click();
      } else {
        el.dispatchEvent(new ME('click', mkInit(i, 0)));
      }
      if (i === 2) {
        el.dispatchEvent(new ME('dblclick', mkInit(2, 0)));
      }
    } else if (btn === 2) {
      el.dispatchEvent(new ME('contextmenu', mkInit(i, 0)));
    } else {
      el.dispatchEvent(new ME('auxclick', mkInit(i, 0)));
    }
  }
  return { found: true, tag: (el.tagName || '').toLowerCase() };
}"#;

pub(crate) const DOM_DRAG_FALLBACK_JS: &str = r#"function(fromSel, toSel, fx, fy, tx, ty) {
  const srcHit = fromSel ? { el: fromSel, x: fx, y: fy } : deepElementFromPoint(document, fx, fy);
  if (!srcHit || !srcHit.el) return { ok: false, reason: 'source element not found' };
  const dstHit = toSel ? { el: toSel, x: tx, y: ty } : deepElementFromPoint(document, tx, ty);
  if (toSel && (!dstHit || !dstHit.el)) return { ok: false, reason: 'target element not found' };
  const src = srcHit.el;
  const dst = (dstHit && dstHit.el) || (src.ownerDocument && src.ownerDocument.body) || document.body || src;
  const sx = srcHit.x;
  const sy = srcHit.y;
  const ex = dstHit ? dstHit.x : tx;
  const ey = dstHit ? dstHit.y : ty;
  const mx = (sx + ex) / 2;
  const my = (sy + ey) / 2;
  const srcWin = (src.ownerDocument && src.ownerDocument.defaultView) || window;
  const dstWin = (dst.ownerDocument && dst.ownerDocument.defaultView) || window;
  const mkMouse = (win, x, y, buttons) => ({
    bubbles: true,
    cancelable: true,
    composed: true,
    view: win,
    clientX: x,
    clientY: y,
    button: 0,
    buttons: buttons,
  });
  const dispatchPtr = (el, win, type, x, y, buttons) => {
    const PE = win.PointerEvent || (typeof PointerEvent === 'function' ? PointerEvent : null);
    if (typeof PE === 'function') {
      el.dispatchEvent(new PE(type, Object.assign({ pointerId: 1, pointerType: 'mouse', isPrimary: true }, mkMouse(win, x, y, buttons))));
    }
  };
  const dispatchMouse = (el, win, type, x, y, buttons) => {
    const ME = win.MouseEvent || MouseEvent;
    el.dispatchEvent(new ME(type, mkMouse(win, x, y, buttons)));
  };
  let dt = null;
  try {
    const DTCtor = srcWin.DataTransfer || (typeof DataTransfer === 'function' ? DataTransfer : null);
    if (typeof DTCtor === 'function') dt = new DTCtor();
  } catch (_) { dt = null; }
  const dispatchDrag = (el, win, type, x, y) => {
    const DE = win.DragEvent || (typeof DragEvent === 'function' ? DragEvent : null);
    let ev = null;
    if (typeof DE === 'function') {
      try {
        ev = new DE(type, Object.assign(mkMouse(win, x, y, 1), dt ? { dataTransfer: dt } : {}));
      } catch (_) {
        ev = new DE(type, mkMouse(win, x, y, 1));
      }
    } else {
      ev = new Event(type, { bubbles: true, cancelable: true, composed: true });
    }
    if (dt && !ev.dataTransfer) {
      try { Object.defineProperty(ev, 'dataTransfer', { value: dt }); } catch (_) {}
    }
    el.dispatchEvent(ev);
  };
  const dragEl = src.draggable ? src : ((typeof src.closest === 'function' && src.closest('[draggable="true"]')) || src);
  dispatchPtr(src, srcWin, 'pointerdown', sx, sy, 1);
  dispatchMouse(src, srcWin, 'mousedown', sx, sy, 1);
  dispatchDrag(dragEl, srcWin, 'dragstart', sx, sy);
  dispatchPtr(src, srcWin, 'pointermove', mx, my, 1);
  dispatchMouse(src, srcWin, 'mousemove', mx, my, 1);
  dispatchPtr(dst, dstWin, 'pointermove', ex, ey, 1);
  dispatchMouse(dst, dstWin, 'mousemove', ex, ey, 1);
  dispatchDrag(dst, dstWin, 'dragenter', ex, ey);
  dispatchDrag(dst, dstWin, 'dragover', ex, ey);
  dispatchDrag(dst, dstWin, 'drop', ex, ey);
  dispatchDrag(dragEl, srcWin, 'dragend', ex, ey);
  dispatchPtr(dst, dstWin, 'pointerup', ex, ey, 0);
  dispatchMouse(dst, dstWin, 'mouseup', ex, ey, 0);
  return {
    ok: true,
    src_tag: (src.tagName || '').toLowerCase(),
    dst_tag: (dst.tagName || '').toLowerCase(),
    draggable: Boolean(dragEl && dragEl.draggable),
  };
}"#;

pub(crate) const ACTIONABILITY_FN_JS: &str = r#"function() {
  const el = (this && this.nodeType === 3) ? this.parentElement : this;
  if (!el || el.isConnected === false) {
    return { ok: false, ready: false, found: false, occluded: false, reason: 'element is disconnected' };
  }
  if (el.disabled || (typeof el.getAttribute === 'function' && el.getAttribute('aria-disabled') === 'true')) {
    return { ok: false, ready: false, found: true, occluded: false, reason: 'element is disabled' };
  }
  const doc = el.ownerDocument || document;
  const win = (doc && doc.defaultView) || window;
  {
    const frames = [];
    let w = win;
    let d = 0;
    while (w && w.parent && w !== w.parent && d < 16) {
      let frame = null;
      try { frame = w.frameElement; } catch (_) { break; }
      if (!frame) break;
      frames.push(frame);
      w = w.parent;
      d++;
    }
    const isFullyInView = (target, view) => {
      if (!target || typeof target.getBoundingClientRect !== 'function') return false;
      const tr = target.getBoundingClientRect();
      if (!(tr.width > 0 && tr.height > 0)) return false;
      const tvw = view && typeof view.innerWidth === 'number' ? view.innerWidth : 0;
      const tvh = view && typeof view.innerHeight === 'number' ? view.innerHeight : 0;
      if (!(tvw > 0 && tvh > 0)) return false;
      if (tr.left < 0 || tr.top < 0 || tr.right > tvw || tr.bottom > tvh) return false;
      const tdoc = target.ownerDocument;
      let anc = target.parentElement;
      let guard = 0;
      while (anc && anc !== (tdoc && tdoc.body) && anc !== (tdoc && tdoc.documentElement) && guard < 32) {
        guard++;
        const cs = view && typeof view.getComputedStyle === 'function' ? view.getComputedStyle(anc) : null;
        if (cs && /(auto|scroll|clip|hidden)/.test((cs.overflowY || '') + ' ' + (cs.overflowX || ''))) {
          const ar = typeof anc.getBoundingClientRect === 'function' ? anc.getBoundingClientRect() : null;
          if (ar && ar.width > 0 && ar.height > 0) {
            if (tr.top < ar.top || tr.bottom > ar.bottom || tr.left < ar.left || tr.right > ar.right) {
              return false;
            }
          }
        }
        anc = anc.parentElement;
      }
      return true;
    };
    for (let i = frames.length - 1; i >= 0; i--) {
      const fwin = frames[i].ownerDocument && frames[i].ownerDocument.defaultView;
      if (!isFullyInView(frames[i], fwin) && typeof frames[i].scrollIntoView === 'function') {
        try { frames[i].scrollIntoView({ block: 'center', inline: 'center' }); } catch (_) {}
      }
    }
    if (!isFullyInView(el, win) && typeof el.scrollIntoView === 'function') {
      el.scrollIntoView({ block: 'center', inline: 'center' });
    }
  }
  if (el.isConnected === false) {
    return { ok: false, ready: false, found: false, occluded: false, reason: 'element is disconnected' };
  }
  const style = win && typeof win.getComputedStyle === 'function' ? win.getComputedStyle(el) : null;
  if (style && (style.display === 'none' || style.visibility === 'hidden')) {
    return { ok: false, ready: false, found: true, occluded: false, reason: 'element is hidden' };
  }
  const r = typeof el.getBoundingClientRect === 'function'
    ? el.getBoundingClientRect()
    : { left: 0, top: 0, width: 1, height: 1 };
  if (!(r.width > 0 && r.height > 0)) {
    return { ok: false, ready: false, found: true, occluded: false, reason: 'element has zero bounding rect' };
  }
  const x = typeof r.left === 'number' ? r.left : (r.x || 0);
  const y = typeof r.top === 'number' ? r.top : (r.y || 0);
  let hitX = x + r.width / 2;
  let hitY = y + r.height / 2;
  let occluded = false;
  let occludedBy = null;

  const describeHit = (hit) => {
    const ht = (hit.tagName || '').toLowerCase();
    const hid = hit.id ? ('#' + hit.id) : '';
    const hcls = typeof hit.className === 'string' && hit.className.trim()
      ? ('.' + hit.className.trim().split(/\s+/).slice(0, 2).join('.'))
      : '';
    const htxt = ((hit.innerText || hit.textContent || '').replace(/\s+/g, ' ').trim()).slice(0, 32);
    return ht + hid + hcls + (htxt ? (' "' + htxt + '"') : '');
  };

  const probePoint = (px, py) => {
    // document.elementFromPoint retargets to the outer host. Check each
    // tree on the path, including closed roots reachable from the target.
    let expected = el;
    while (expected) {
      const root = (expected.getRootNode && expected.getRootNode()) || doc;
      if (typeof root.elementFromPoint !== 'function') break;
      const hit = root.elementFromPoint(px, py);
      if (!hit || (hit !== expected && !(expected.contains && expected.contains(hit)))) {
        return { occluded: true, by: hit ? describeHit(hit) : null };
      }
      expected = root.host;
    }
    return { occluded: false, by: null };
  };

  if (doc && typeof doc.elementFromPoint === 'function') {
    const vw = (win && typeof win.innerWidth === 'number' && win.innerWidth > 0) ? win.innerWidth : 0;
    const vh = (win && typeof win.innerHeight === 'number' && win.innerHeight > 0) ? win.innerHeight : 0;
    let vx0 = x, vy0 = y, vx1 = x + r.width, vy1 = y + r.height;
    if (vw > 0 && vh > 0) {
      const cx0 = Math.max(vx0, 0), cy0 = Math.max(vy0, 0);
      const cx1 = Math.min(vx1, vw), cy1 = Math.min(vy1, vh);
      if (cx1 - cx0 >= 1 && cy1 - cy0 >= 1) {
        vx0 = cx0; vy0 = cy0; vx1 = cx1; vy1 = cy1;
      }
    }
    const vwBox = vx1 - vx0;
    const vhBox = vy1 - vy0;
    const fractions = [
      [0.5, 0.5],
      [0.15, 0.15],
      [0.85, 0.15],
      [0.15, 0.85],
      [0.85, 0.85],
      [0.15, 0.5],
      [0.85, 0.5],
      [0.5, 0.15],
      [0.5, 0.85],
    ];
    let foundClear = false;
    let firstBy = null;
    for (let i = 0; i < fractions.length; i++) {
      const px = vx0 + vwBox * fractions[i][0];
      const py = vy0 + vhBox * fractions[i][1];
      if (vw > 0 && vh > 0 && (px < 0 || py < 0 || px >= vw || py >= vh)) {
        continue;
      }
      const res = probePoint(px, py);
      if (!res.occluded) {
        hitX = px;
        hitY = py;
        foundClear = true;
        break;
      }
      if (!firstBy && res.by) firstBy = res.by;
    }
    if (!foundClear) {
      occluded = true;
      occludedBy = firstBy;
    }
  }

  let offX = 0;
  let offY = 0;
  let reachedTop = true;
  {
    let w = win;
    let d = 0;
    while (w && w.parent && w !== w.parent && d < 16) {
      let frame = null;
      try { frame = w.frameElement; } catch (_) { reachedTop = false; break; }
      if (!frame || typeof frame.getBoundingClientRect !== 'function') { reachedTop = false; break; }
      const fr = frame.getBoundingClientRect();
      const fwin = frame.ownerDocument && frame.ownerDocument.defaultView;
      const cs = fwin && typeof fwin.getComputedStyle === 'function' ? fwin.getComputedStyle(frame) : null;
      const bl = cs ? (parseFloat(cs.borderLeftWidth) || 0) : 0;
      const bt = cs ? (parseFloat(cs.borderTopWidth) || 0) : 0;
      const pl = cs ? (parseFloat(cs.paddingLeft) || 0) : 0;
      const pt = cs ? (parseFloat(cs.paddingTop) || 0) : 0;
      offX += fr.left + bl + pl;
      offY += fr.top + bt + pt;
      w = w.parent;
      d++;
    }
    if (w && w.parent && w !== w.parent) {
      reachedTop = false;
    }
  }

  return {
    ok: !occluded,
    ready: !occluded,
    found: true,
    occluded,
    occluded_by: occludedBy,
    reason: occluded ? (occludedBy ? ('element is occluded by ' + occludedBy) : 'element is occluded by another element') : '',
    cx: hitX,
    cy: hitY,
    click_x: hitX + offX,
    click_y: hitY + offY,
    reached_top: reachedTop,
    x,
    y,
    width: r.width,
    height: r.height,
  };
}"#;

// Walk the same chain for both measurement and delivery. A non-scrolling
// same-origin frame (or shadow root) should not swallow the parent's wheel.
pub(crate) const SCROLL_CHAIN_JS: &str = r#"function* scrollChain(px, py) {
  const hit = deepElementFromPoint(document, px, py);
  let el = hit?.el || document.documentElement;
  while (el) {
    const doc = el.ownerDocument, win = doc.defaultView;
    const root = el === doc.documentElement || el === doc.scrollingElement;
    if (root) el = doc.scrollingElement || doc.documentElement;
    const st = win.getComputedStyle(el);
    const canY = el.scrollHeight > el.clientHeight && (root || /auto|scroll|overlay/.test(st.overflowY));
    const canX = el.scrollWidth > el.clientWidth && (root || /auto|scroll|overlay/.test(st.overflowX));
    if (canY || canX || (root && doc === document)) yield {el, st, canY, canX};
    el = root ? (doc === document ? null : win.frameElement) : el.parentElement || el.getRootNode().host;
  }
}"#;

pub(crate) const SCROLL_DOM_AT_POINT_JS: &str = r#"function(px, py, dx, dy) {
  for (const {el, st, canY, canX} of scrollChain(px, py)) {
    const bx = el.scrollLeft, by = el.scrollTop;
    el.scrollBy({left: canX ? dx : 0, top: canY ? dy : 0, behavior: 'instant'});
    if (el.scrollLeft !== bx || el.scrollTop !== by) return true;
    if ((dy && canY && st.overscrollBehaviorY !== 'auto') ||
        (dx && canX && st.overscrollBehaviorX !== 'auto')) break;
  }
  return false;
}"#;

pub(crate) const READ_SCROLL_POS_AT_POINT_JS: &str = r#"function(px, py) {
  const chain = Array.from(scrollChain(px, py));
  const {el} = chain[0];
  const maxY = Math.max(0, el.scrollHeight - el.clientHeight);
  return {
    scroll_pos_x: el.scrollLeft,
    scroll_pos_y: el.scrollTop,
    chain_x: chain.reduce((sum, c) => sum + c.el.scrollLeft, 0),
    chain_y: chain.reduce((sum, c) => sum + c.el.scrollTop, 0),
    max_scroll_x: Math.max(0, el.scrollWidth - el.clientWidth),
    max_scroll_y: maxY,
    at_top: el.scrollTop <= 1,
    at_bottom: el.scrollTop >= maxY - 1,
    can_scroll_up: chain.some(c => c.el.scrollTop > 1),
    can_scroll_down: chain.some(c => c.el.scrollTop < Math.max(0, c.el.scrollHeight - c.el.clientHeight) - 1),
    can_scroll_left: chain.some(c => c.el.scrollLeft > 1),
    can_scroll_right: chain.some(c => c.el.scrollLeft < Math.max(0, c.el.scrollWidth - c.el.clientWidth) - 1),
  };
}"#;

pub(crate) const ELEMENT_VISIBLE_FN_JS: &str = r#"function() {
  const el = (this && this.nodeType === 3) ? this.parentElement : this;
  if (!el || el.isConnected === false) return { found: false, visible: false };
  const view = (el.ownerDocument && el.ownerDocument.defaultView) || window;
  const style = view && typeof view.getComputedStyle === 'function' ? view.getComputedStyle(el) : null;
  const rect = el.getBoundingClientRect ? el.getBoundingClientRect() : { width: 1, height: 1 };
  const visible = (!style || (style.display !== 'none' && style.visibility !== 'hidden' && parseFloat(style.opacity || '1') > 0)) && (rect.width > 0 || rect.height > 0);
  return { found: true, visible: visible };
}"#;
