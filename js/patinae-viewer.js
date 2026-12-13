var Ps = Object.defineProperty;
var Ms = (s, e, t) => e in s ? Ps(s, e, { enumerable: !0, configurable: !0, writable: !0, value: t }) : s[e] = t;
var b = (s, e, t) => Ms(s, typeof e != "symbol" ? e + "" : e, t);
class Ds {
  constructor(e) {
    b(this, "container");
    b(this, "pool", []);
    b(this, "activeCount", 0);
    b(this, "highlights", []);
    this.container = document.createElement("div"), this.container.style.position = "absolute", this.container.style.top = "0", this.container.style.left = "0", this.container.style.width = "100%", this.container.style.height = "100%", this.container.style.pointerEvents = "none", this.container.style.overflow = "hidden", e.appendChild(this.container);
  }
  update(e, t) {
    for (; this.pool.length < e.length; ) {
      const n = document.createElement("span");
      n.style.position = "absolute", n.style.whiteSpace = "nowrap", n.style.fontFamily = "-apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, sans-serif", n.style.textShadow = "0 0 3px rgba(0,0,0,0.8), 0 0 6px rgba(0,0,0,0.5)", n.style.display = "none", this.container.appendChild(n), this.pool.push(n);
    }
    for (let n = 0; n < e.length; n++) {
      const r = e[n], a = this.pool[n], c = r.x / t, h = r.y / t;
      a.style.left = `${c}px`, a.style.top = `${h}px`, a.textContent = r.text, a.style.fontSize = `${r.size}px`, a.style.transform = `translate(${-r.anchor_x * 100}%, ${-r.anchor_y * 100}%)`, a.style.color = Is(r.color), a.dataset.alignment = r.alignment, a.dataset.ownerId = String(r.owner_id), a.dataset.insertionOrdinal = String(r.insertion_ordinal), a.dataset.displayOrder = String(r.display_order), a.style.display = "";
    }
    for (let n = e.length; n < this.activeCount; n++)
      this.pool[n].style.display = "none";
    return this.activeCount = e.length, e.map((n, r) => {
      const a = this.pool[r].getBoundingClientRect();
      return {
        owner_id: n.owner_id,
        insertion_ordinal: n.insertion_ordinal,
        width: a.width,
        height: a.height
      };
    });
  }
  highlight(e) {
    for (let t = 0; t < this.activeCount; t++) {
      const n = this.pool[t], r = e[t] ?? 0;
      this.highlights[t] !== r && (this.highlights[t] = r, n.style.outline = r === 2 ? "2px solid #67e8f9" : r === 1 ? "1px solid #67e8f980" : "none", n.style.outlineOffset = "2px", n.style.borderRadius = "3px", n.style.background = r === 2 ? "#164e6380" : r === 1 ? "#164e6330" : "transparent");
    }
  }
  destroy() {
    this.container.remove();
  }
}
function Is(s) {
  const e = Math.round(ft(s[0]) * 255), t = Math.round(ft(s[1]) * 255), n = Math.round(ft(s[2]) * 255), r = ft(s[3]);
  return `rgba(${e}, ${t}, ${n}, ${r})`;
}
function ft(s) {
  return Math.min(1, Math.max(0, s));
}
const $s = 25, Ns = [0, 1, 2, 3, 4], zs = 240;
class Fs {
  constructor(e) {
    b(this, "wasm", null);
    b(this, "canvas");
    b(this, "animFrameId", 0);
    b(this, "resizeObserver", null);
    b(this, "labelOverlay");
    b(this, "_deferred", !1);
    b(this, "_revealDuration", 150);
    b(this, "dpr", 1);
    b(this, "eventAbort", new AbortController());
    b(this, "macos", /Mac|iPhone|iPad/.test(navigator.platform));
    /** `MouseEvent.buttons` bitmask the WASM side currently believes is pressed. */
    b(this, "buttonMask", 0);
    b(this, "clickStart", null);
    b(this, "fatalError", null);
    b(this, "fatalLabel", null);
    b(this, "queuedHover", null);
    b(this, "frameTimes", []);
    b(this, "lastFrameMs", 0);
    b(this, "frameCount", 0);
    b(this, "skipNextFrameTiming", !1);
    /** Called with the raw WASM pick result (PickHitInfo | null) on each click. */
    b(this, "onPick", null);
    /** Called for renderer warnings produced outside direct command execution. */
    b(this, "onOutput", null);
    this.container = e, getComputedStyle(e).position === "static" && (e.style.position = "relative"), this.canvas = document.createElement("canvas"), this.canvas.id = "patinae-canvas-" + Math.random().toString(36).slice(2, 8), this.canvas.style.width = "100%", this.canvas.style.height = "100%", this.canvas.style.display = "block", this.canvas.tabIndex = 0, e.appendChild(this.canvas), this.labelOverlay = new Ds(e);
  }
  /**
   * Initialise the viewer.
   *
   * @param options.picking — whether to allocate hit-test picking readback
   *   resources (Rg32Uint half-res target + readback buffers).
   *   Read-only viewers should leave it `false` to save VRAM. Defaults to
   *   `false`. The choice is baked in at WASM construction; changing
   *   later requires re-creating the viewer.
   * @param options.selectionOverlay — whether to draw visible selection /
   *   hover overlays. Defaults to `options.picking`.
   * @param options.memoryProfile — optional renderer memory profile override:
   *   "performance", "balanced", "lite", "manual:<MiB>", or "auto".
   */
  async init(e = {}) {
    const t = await import("./patinae_web-CPzSyOQr.js");
    await t.default(), this.syncCanvasSize();
    const n = e.picking ?? !1, r = e.selectionOverlay ?? n, a = e.memoryProfile ?? "auto", c = t.WebViewer, h = a === "auto" ? await c.create(
      this.canvas.id,
      n,
      r
    ) : await c.createWithMemoryProfile(
      this.canvas.id,
      n,
      r,
      a
    );
    return this.wasm = h, this.fatalError = null, this.fatalLabel = null, this.syncCanvasSize(), this.requireWasm(
      "resize",
      (o) => o.resize(this.canvas.width, this.canvas.height)
    ), this.bindEvents(), this.startLoop(), h;
  }
  get isFailed() {
    return this.fatalError !== null;
  }
  get lastError() {
    return this.fatalError;
  }
  /** Task lookup and validation failures belong to the request, not the renderer. */
  requestWasm(e, t) {
    if (this.fatalError !== null) throw this.stoppedError(e);
    if (!this.wasm) throw new Error(`Patinae viewer is not initialized; cannot call ${e}`);
    return t(this.wasm);
  }
  callWasm(e, t) {
    if (this.fatalError !== null) return;
    const n = this.wasm;
    if (n)
      try {
        return t(n);
      } catch (r) {
        this.recordFatal(e, r);
        return;
      }
  }
  requireWasm(e, t) {
    if (this.fatalError !== null)
      throw this.stoppedError(e);
    const n = this.wasm;
    if (!n)
      throw new Error(
        `Patinae viewer is not initialized; cannot call ${e}`
      );
    try {
      return t(n);
    } catch (r) {
      throw this.recordFatal(e, r), r;
    }
  }
  queryWasm(e, t, n) {
    return !this.wasm && this.fatalError === null ? t : this.requireWasm(e, n);
  }
  get isDeferred() {
    return this._deferred;
  }
  setDeferred(e, t = 150) {
    this._deferred = e, this._revealDuration = t, e && (this.container.style.opacity = "0");
  }
  reveal() {
    return this._deferred ? (this._deferred = !1, new Promise((e) => {
      this.container.style.transition = `opacity ${this._revealDuration}ms ease-in`, this.container.offsetHeight, this.container.style.opacity = "1";
      let t = !1;
      const n = () => {
        t || (t = !0, this.container.removeEventListener("transitionend", n), this.container.style.transition = "", e());
      };
      this.container.addEventListener("transitionend", n), setTimeout(n, this._revealDuration + 50);
    })) : Promise.resolve();
  }
  destroy() {
    var t;
    this.animFrameId && (cancelAnimationFrame(this.animFrameId), this.animFrameId = 0), this.eventAbort.abort(), (t = this.resizeObserver) == null || t.disconnect(), this.labelOverlay.destroy(), this.canvas.remove();
    const e = this.wasm;
    this.wasm = null, e == null || e.free();
  }
  getPerformanceSnapshot() {
    const e = this.frameTimes.length > 0 ? this.frameTimes.reduce((n, r) => n + r, 0) / this.frameTimes.length : 0, t = this.callWasm(
      "get_performance_snapshot",
      (n) => n.get_performance_snapshot()
    ) ?? null;
    return {
      frame_count: this.frameCount,
      avg_frame_ms: e,
      median_frame_ms: Kn(this.frameTimes, 0.5),
      p95_frame_ms: Kn(this.frameTimes, 0.95),
      last_frame_ms: this.lastFrameMs,
      wasm: t
    };
  }
  resetPerformanceStats() {
    this.frameTimes = [], this.lastFrameMs = 0, this.frameCount = 0, this.skipNextFrameTiming = !0, this.callWasm(
      "reset_performance_stats",
      (e) => e.reset_performance_stats()
    );
  }
  recordFatal(e, t) {
    this.fatalError === null && (this.fatalError = t, this.fatalLabel = e, this.clickStart = null, this.animFrameId && (cancelAnimationFrame(this.animFrameId), this.animFrameId = 0), console.error(
      `[Patinae] WASM call failed in ${e}; viewer stopped.`,
      t
    ));
  }
  stoppedError(e) {
    const t = this.fatalLabel ?? "unknown";
    return new Error(
      `Patinae viewer stopped after WASM call ${t} failed; cannot call ${e}`,
      { cause: this.fatalError }
    );
  }
  // ---------------------------------------------------------------------------
  // Render loop
  // ---------------------------------------------------------------------------
  startLoop() {
    let e = performance.now();
    const t = (n) => {
      var h;
      if (this.animFrameId = requestAnimationFrame(t), !this.wasm || this.isFailed) return;
      this.dpr !== (window.devicePixelRatio || 1) && this.resizeViewport();
      const r = Math.min((n - e) / 1e3, 0.1);
      if (this.lastFrameMs = n - e, this.skipNextFrameTiming ? this.skipNextFrameTiming = !1 : this.lastFrameMs > 0 && (this.frameTimes.push(this.lastFrameMs), this.frameTimes.length > zs && this.frameTimes.shift(), this.frameCount++), e = n, this.callWasm("process_input", (o) => o.process_input()), this.isFailed || (this.callWasm("update_animations", (o) => o.update_animations(r)), this.isFailed)) return;
      const a = this.queuedHover;
      if (a && (this.queuedHover = null, this.callWasm(
        "process_hover",
        (o) => o.process_hover(a.x, a.y)
      ), this.isFailed) || (this.callWasm("poll_pending_picks", (o) => o.poll_pending_picks()), this.isFailed)) return;
      if (this.callWasm("needs_redraw", (o) => o.needs_redraw())) {
        if (this.callWasm("render_frame", (d) => d.render_frame()), this.isFailed || (this.drainRendererWarnings(), this.isFailed)) return;
        const o = this.callWasm(
          "get_labels",
          (d) => d.get_labels()
        );
        if (this.isFailed) return;
        const m = this.labelOverlay.update(o ?? [], this.dpr);
        this.callWasm("set_label_bounds", (d) => d.set_label_bounds(m));
      }
      this.updateManipulationAffordance();
      const c = this.callWasm(
        "take_completed_pick",
        (o) => o.take_completed_pick()
      );
      this.isFailed || c !== void 0 && ((h = this.onPick) == null || h.call(this, c ?? null));
    };
    this.animFrameId = requestAnimationFrame(t);
  }
  drainRendererWarnings() {
    var t;
    const e = this.callWasm("takeWarnings", (n) => {
      const r = n.takeWarnings;
      return r ? r.call(n) : null;
    });
    if (e)
      for (const n of e.messages ?? [])
        (t = this.onOutput) == null || t.call(this, n);
  }
  // ---------------------------------------------------------------------------
  // Event binding
  // ---------------------------------------------------------------------------
  /**
   * Release any button the renderer still believes is pressed but that the
   * event's `buttons` bitmask says is not.
   *
   * Pointer capture covers the common "released outside the canvas" case, but
   * capture can be denied or silently dropped (another element captured first,
   * OS-level focus loss, a native drag starting). Without this reconciliation
   * the renderer keeps the button latched and the camera stays stuck in a drag
   * on the next mouse move.
   */
  reconcileButtons(e) {
    for (const t of Ns) {
      const n = Gt(t);
      if (!(!(this.buttonMask & n) || e.buttons & n)) {
        if (t === 0) {
          this.cancelPointer();
          return;
        }
        this.buttonMask &= ~n, this.callWasm(
          "on_mouse_up",
          (r) => r.on_mouse_up(e.offsetX, e.offsetY, t)
        );
      }
    }
  }
  updateManipulationAffordance() {
    const e = this.callWasm(
      "label_highlights",
      (t) => t.label_highlights()
    );
    this.labelOverlay.highlight(e ?? []), this.canvas.style.cursor = this.callWasm(
      "manipulation_cursor",
      (t) => t.manipulation_cursor()
    ) ?? "default";
  }
  cancelPointer() {
    this.callWasm("cancel_pointer", (e) => e.cancel_pointer()), this.buttonMask = 0, this.clickStart = null, this.queuedHover = { x: -1, y: -1 }, this.updateManipulationAffordance();
  }
  bindEvents() {
    const e = this.canvas;
    this.dpr = window.devicePixelRatio || 1, this.callWasm(
      "configure_interaction",
      (r) => r.configure_interaction(this.macos, this.dpr)
    );
    const t = this.eventAbort.signal, n = (r) => {
      if (r.key === "Escape") {
        this.cancelPointer();
        return;
      }
      this.callWasm("on_modifiers", (a) => a.on_modifiers(qe(r))), this.updateManipulationAffordance();
    };
    window.addEventListener("keydown", n, { signal: t }), window.addEventListener("keyup", n, { signal: t }), window.addEventListener("blur", () => this.cancelPointer(), { signal: t }), document.addEventListener(
      "visibilitychange",
      () => {
        document.hidden && this.cancelPointer();
      },
      { signal: t }
    ), e.addEventListener("pointerdown", (r) => {
      r.preventDefault(), e.focus();
      try {
        e.setPointerCapture(r.pointerId);
      } catch {
      }
      this.reconcileButtons(r), this.buttonMask |= Gt(r.button), this.callWasm(
        "on_mouse_down",
        (a) => a.on_mouse_down(r.offsetX, r.offsetY, r.button, qe(r))
      ), !this.isFailed && r.button === 0 && (this.clickStart = { x: r.offsetX, y: r.offsetY });
    }), e.addEventListener("pointermove", (r) => {
      this.reconcileButtons(r), this.callWasm(
        "on_mouse_move",
        (a) => a.on_mouse_move(r.offsetX, r.offsetY, qe(r))
      ), !this.isFailed && (this.queuedHover = {
        x: r.offsetX * this.dpr,
        y: r.offsetY * this.dpr
      });
    }), e.addEventListener("pointerenter", (r) => this.reconcileButtons(r)), e.addEventListener("pointerup", (r) => {
      this.buttonMask &= ~Gt(r.button), e.hasPointerCapture(r.pointerId) && e.releasePointerCapture(r.pointerId), this.callWasm("on_modifiers", (c) => c.on_modifiers(qe(r)));
      const a = this.callWasm(
        "on_mouse_up",
        (c) => c.on_mouse_up(r.offsetX, r.offsetY, r.button)
      );
      if (!this.isFailed) {
        if (!a && r.button === 0 && this.clickStart !== null) {
          const c = r.offsetX - this.clickStart.x, h = r.offsetY - this.clickStart.y;
          if (c * c + h * h < $s && (this.callWasm(
            "pick_at_screen",
            (o) => o.pick_at_screen(r.offsetX * this.dpr, r.offsetY * this.dpr)
          ), this.isFailed))
            return;
        }
        r.button === 0 && (this.clickStart = null);
      }
    }), e.addEventListener("pointercancel", () => this.cancelPointer()), e.addEventListener("lostpointercapture", () => {
      this.buttonMask !== 0 && this.cancelPointer();
    }), e.addEventListener("mouseleave", () => {
      this.callWasm("leave_pointer", (r) => r.leave_pointer()), this.updateManipulationAffordance(), this.clickStart = null, this.queuedHover = { x: -1, y: -1 };
    }), e.addEventListener(
      "wheel",
      (r) => {
        r.preventDefault(), this.callWasm(
          "on_wheel",
          (a) => a.on_wheel(r.deltaY, qe(r))
        );
      },
      { passive: !1 }
    ), e.addEventListener("contextmenu", (r) => r.preventDefault()), this.resizeObserver = new ResizeObserver(() => this.resizeViewport()), this.resizeObserver.observe(this.container);
  }
  resizeViewport() {
    this.cancelPointer(), this.dpr = window.devicePixelRatio || 1, this.callWasm(
      "configure_interaction",
      (e) => e.configure_interaction(this.macos, this.dpr)
    ), this.syncCanvasSize(), this.callWasm(
      "resize",
      (e) => e.resize(this.canvas.width, this.canvas.height)
    );
  }
  syncCanvasSize() {
    const e = window.devicePixelRatio || 1, t = this.canvas.getBoundingClientRect();
    this.canvas.width = Math.round(t.width * e), this.canvas.height = Math.round(t.height * e);
  }
}
function Gt(s) {
  switch (s) {
    case 0:
      return 1;
    // left
    case 1:
      return 4;
    // middle
    case 2:
      return 2;
    // right
    default:
      return 0;
  }
}
function qe(s) {
  let e = 0;
  return s.shiftKey && (e |= 1), s.ctrlKey && (e |= 2), s.altKey && (e |= 4), s.metaKey && (e |= 8), e;
}
function Kn(s, e) {
  if (s.length === 0) return 0;
  const t = [...s].sort((r, a) => r - a), n = Math.round((t.length - 1) * Math.min(Math.max(e, 0), 1));
  return t[n] ?? 0;
}
class Ws {
  constructor() {
    b(this, "listeners", /* @__PURE__ */ new Map());
  }
  on(e, t) {
    this.listeners.has(e) || this.listeners.set(e, /* @__PURE__ */ new Set()), this.listeners.get(e).add(t);
  }
  off(e, t) {
    var n;
    (n = this.listeners.get(e)) == null || n.delete(t);
  }
  emit(e, t) {
    for (const n of this.listeners.get(e) ?? [])
      try {
        n(t);
      } catch (r) {
        console.error(`Event handler error (${e}):`, r);
      }
  }
}
function cn() {
  return { async: !1, breaks: !1, extensions: null, gfm: !0, hooks: null, pedantic: !1, renderer: null, silent: !1, tokenizer: null, walkTokens: null };
}
var ve = cn();
function Er(s) {
  ve = s;
}
var Te = { exec: () => null };
function Pe(s) {
  let e = [];
  return (t) => {
    let n = Math.max(0, Math.min(3, t - 1)), r = e[n];
    return r || (r = s(n), e[n] = r), r;
  };
}
function E(s, e = "") {
  let t = typeof s == "string" ? s : s.source, n = { replace: (r, a) => {
    let c = typeof a == "string" ? a : a.source;
    return c = c.replace(j.caret, "$1"), t = t.replace(r, c), n;
  }, getRegex: () => new RegExp(t, e) };
  return n;
}
var Us = ((s = "") => {
  try {
    return !!new RegExp("(?<=1)(?<!1)" + s);
  } catch {
    return !1;
  }
})(), j = { codeRemoveIndent: /^(?: {1,4}| {0,3}\t)/gm, outputLinkReplace: /\\([\[\]])/g, indentCodeCompensation: /^(\s+)(?:```)/, beginningSpace: /^\s+/, endingHash: /#$/, startingSpaceChar: /^ /, endingSpaceChar: / $/, nonSpaceChar: /[^ ]/, newLineCharGlobal: /\n/g, tabCharGlobal: /\t/g, multipleSpaceGlobal: /\s+/g, blankLine: /^[ \t]*$/, doubleBlankLine: /\n[ \t]*\n[ \t]*$/, blockquoteStart: /^ {0,3}>/, blockquoteSetextReplace: /\n {0,3}((?:=+|-+) *)(?=\n|$)/g, blockquoteSetextReplace2: /^ {0,3}>[ \t]?/gm, listReplaceNesting: /^ {1,4}(?=( {4})*[^ ])/g, listIsTask: /^\[[ xX]\] +\S/, listReplaceTask: /^\[[ xX]\] +/, listTaskCheckbox: /\[[ xX]\]/, anyLine: /\n.*\n/, hrefBrackets: /^<(.*)>$/, tableDelimiter: /[:|]/, tableAlignChars: /^\||\| *$/g, tableRowBlankLine: /\n[ \t]*$/, tableAlignRight: /^ *-+: *$/, tableAlignCenter: /^ *:-+: *$/, tableAlignLeft: /^ *:-+ *$/, startATag: /^<a /i, endATag: /^<\/a>/i, startPreScriptTag: /^<(pre|code|kbd|script)(\s|>)/i, endPreScriptTag: /^<\/(pre|code|kbd|script)(\s|>)/i, startAngleBracket: /^</, endAngleBracket: />$/, pedanticHrefTitle: /^([^'"]*[^\s])\s+(['"])(.*)\2/, unicodeAlphaNumeric: /[\p{L}\p{N}]/u, escapeTest: /[&<>"']/, escapeReplace: /[&<>"']/g, escapeTestNoEncode: /[<>"']|&(?!(#\d{1,7}|#[Xx][a-fA-F0-9]{1,6}|\w+);)/, escapeReplaceNoEncode: /[<>"']|&(?!(#\d{1,7}|#[Xx][a-fA-F0-9]{1,6}|\w+);)/g, caret: /(^|[^\[])\^/g, percentDecode: /%25/g, findPipe: /\|/g, splitPipe: / \|/, slashPipe: /\\\|/g, carriageReturn: /\r\n|\r/g, spaceLine: /^ +$/gm, notSpaceStart: /^\S*/, endingNewline: /\n$/, listItemRegex: (s) => new RegExp(`^( {0,3}${s})((?:[	 ][^\\n]*)?(?:\\n|$))`), nextBulletRegex: Pe((s) => new RegExp(`^ {0,${s}}(?:[*+-]|\\d{1,9}[.)])((?:[ 	][^\\n]*)?(?:\\n|$))`)), hrRegex: Pe((s) => new RegExp(`^ {0,${s}}((?:- *){3,}|(?:_ *){3,}|(?:\\* *){3,})(?:\\n+|$)`)), fencesBeginRegex: Pe((s) => new RegExp(`^ {0,${s}}(?:\`\`\`|~~~)`)), headingBeginRegex: Pe((s) => new RegExp(`^ {0,${s}}#`)), htmlBeginRegex: Pe((s) => new RegExp(`^ {0,${s}}<(?:[a-z].*>|!--)`, "i")), blockquoteBeginRegex: Pe((s) => new RegExp(`^ {0,${s}}>`)) }, Bs = /^(?:[ \t]*(?:\n|$))+/, js = /^((?: {4}| {0,3}\t)[^\n]+(?:\n(?:[ \t]*(?:\n|$))*)?)+/, qs = /^ {0,3}(`{3,}(?=[^`\n]*(?:\n|$))|~{3,})([^\n]*)(?:\n|$)(?:|([\s\S]*?)(?:\n|$))(?: {0,3}\1[~`]* *(?=\n|$)|$)/, Qe = /^ {0,3}((?:-[\t ]*){3,}|(?:_[ \t]*){3,}|(?:\*[ \t]*){3,})(?:\n+|$)/, Hs = /^ {0,3}(#{1,6})(?=\s|$)(.*)(?:\n+|$)/, un = / {0,3}(?:[*+-]|\d{1,9}[.)])/, vr = /^(?!bull |blockCode|fences|blockquote|heading|html|table)((?:.|\n(?!\s*?\n|bull |blockCode|fences|blockquote|heading|html|table))+?)\n {0,3}(=+|-+) *(?:\n+|$)/, Sr = E(vr).replace(/bull/g, un).replace(/blockCode/g, /(?: {4}| {0,3}\t)/).replace(/fences/g, / {0,3}(?:`{3,}|~{3,})/).replace(/blockquote/g, / {0,3}>/).replace(/heading/g, / {0,3}#{1,6}(?:\s|$)/).replace(/html/g, / {0,3}<[^\n>]+>\n/).replace(/\|table/g, "").getRegex(), Gs = E(vr).replace(/bull/g, un).replace(/blockCode/g, /(?: {4}| {0,3}\t)/).replace(/fences/g, / {0,3}(?:`{3,}|~{3,})/).replace(/blockquote/g, / {0,3}>/).replace(/heading/g, / {0,3}#{1,6}(?:\s|$)/).replace(/html/g, / {0,3}<[^\n>]+>\n/).replace(/table/g, / {0,3}\|?(?:[:\- ]*\|)+[\:\- ]*\n/).getRegex(), hn = /^([^\n]+(?:\n(?!hr|heading|lheading|blockquote|fences|list|html|table|[ \t]+\n)[^\n]+)*)/, Ys = /^[^\n]+/, pn = /(?!\s*\])(?:\\[\s\S]|[^\[\]\\])+/, Vs = E(/^ {0,3}\[(label)\]: *(?:\n[ \t]*)?([^<\s][^\s]*|<.*?>)(?:(?: +(?:\n[ \t]*)?| *\n[ \t]*)(title))? *(?:\n+|$)/).replace("label", pn).replace("title", /(?:"(?:\\"?|[^"\\])*"|'[^'\n]*(?:\n[^'\n]+)*\n?'|\([^()]*\))/).getRegex(), Xs = E(/^(bull)([ \t][^\n]*?)?(?:\n|$)/).replace(/bull/g, un).getRegex(), xt = "address|article|aside|base|basefont|blockquote|body|caption|center|col|colgroup|dd|details|dialog|dir|div|dl|dt|fieldset|figcaption|figure|footer|form|frame|frameset|h[1-6]|head|header|hr|html|iframe|legend|li|link|main|menu|menuitem|meta|nav|noframes|ol|optgroup|option|p|param|search|section|summary|table|tbody|td|tfoot|th|thead|title|tr|track|ul", fn = /<!--(?:-?>|[\s\S]*?(?:-->|$))/, Zs = E("^ {0,3}(?:<(script|pre|style|textarea)[\\s>][\\s\\S]*?(?:</\\1>[^\\n]*\\n*|$)|comment[^\\n]*(\\n+|$)|<\\?[\\s\\S]*?(?:\\?>[^\\n]*\\n*|$)|<![A-Z][\\s\\S]*?(?:>[^\\n]*\\n*|$)|<!\\[CDATA\\[[\\s\\S]*?(?:\\]\\]>[^\\n]*\\n*|$)|</?(tag)(?: +|\\n|/?>)[\\s\\S]*?(?:(?:\\n[ 	]*)+\\n|$)|<(?!script|pre|style|textarea)([a-z][\\w-]*)(?:attribute)*? */?>(?=[ \\t]*(?:\\n|$))[\\s\\S]*?(?:(?:\\n[ 	]*)+\\n|$)|</(?!script|pre|style|textarea)[a-z][\\w-]*\\s*>(?=[ \\t]*(?:\\n|$))[\\s\\S]*?(?:(?:\\n[ 	]*)+\\n|$))", "i").replace("comment", fn).replace("tag", xt).replace("attribute", / +[a-zA-Z:_][\w.:-]*(?: *= *"[^"\n]*"| *= *'[^'\n]*'| *= *[^\s"'=<>`]+)?/).getRegex(), Ar = (s) => E(hn).replace("hr", Qe).replace("heading", " {0,3}#{1,6}(?:\\s|$)").replace("|lheading", "").replace("|table", "").replace("blockquote", " {0,3}>").replace("fences", " {0,3}(?:`{3,}(?=[^`\\n]*\\n)|~~~)[^\\n]*\\n").replace("list", s).replace("html", "</?(?:tag)(?: +|\\n|/?>)|<(?:script|pre|style|textarea|!--)").replace("tag", xt).getRegex(), Ks = Ar(/ {0,3}(?:[*+-]|1[.)])[ \t]+[^ \t\n]/), Qs = Ar(/ {0,3}(?:[*+-]|\d{1,9}[.)])(?:[ \t]|\n|$)/), Js = E(/^( {0,3}> ?(paragraph|[^\n]*)(?:\n|$))+/).replace("paragraph", Qs).getRegex(), dn = { blockquote: Js, code: js, def: Vs, fences: qs, heading: Hs, hr: Qe, html: Zs, lheading: Sr, list: Xs, newline: Bs, paragraph: Ks, table: Te, text: Ys }, Qn = E("^ *([^\\n ].*)\\n {0,3}((?:\\| *)?:?-+:? *(?:\\| *:?-+:? *)*(?:\\| *)?)(?:\\n((?:(?! *\\n|hr|heading|blockquote|code|fences|list|html).*(?:\\n|$))*)\\n*|$)").replace("hr", Qe).replace("heading", " {0,3}#{1,6}(?:\\s|$)").replace("blockquote", " {0,3}>").replace("code", "(?: {4}| {0,3}	)[^\\n]").replace("fences", " {0,3}(?:`{3,}(?=[^`\\n]*\\n)|~~~)[^\\n]*\\n").replace("list", " {0,3}(?:[*+-]|1[.)])[ \\t]").replace("html", "</?(?:tag)(?: +|\\n|/?>)|<(?:script|pre|style|textarea|!--)").replace("tag", xt).getRegex(), ei = { ...dn, lheading: Gs, table: Qn, paragraph: E(hn).replace("hr", Qe).replace("heading", " {0,3}#{1,6}(?:\\s|$)").replace("|lheading", "").replace("table", Qn).replace("blockquote", " {0,3}>").replace("fences", " {0,3}(?:`{3,}(?=[^`\\n]*\\n)|~~~)[^\\n]*\\n").replace("list", " {0,3}(?:[*+-]|1[.)])[ \\t]+[^ \\t\\n]").replace("html", "</?(?:tag)(?: +|\\n|/?>)|<(?:script|pre|style|textarea|!--)").replace("tag", xt).getRegex() }, ti = { ...dn, html: E(`^ *(?:comment *(?:\\n|\\s*$)|<(tag)[\\s\\S]+?</\\1> *(?:\\n{2,}|\\s*$)|<tag(?:"[^"]*"|'[^']*'|\\s[^'"/>\\s]*)*?/?> *(?:\\n{2,}|\\s*$))`).replace("comment", fn).replace(/tag/g, "(?!(?:a|em|strong|small|s|cite|q|dfn|abbr|data|time|code|var|samp|kbd|sub|sup|i|b|u|mark|ruby|rt|rp|bdi|bdo|span|br|wbr|ins|del|img)\\b)\\w+(?!:|[^\\w\\s@]*@)\\b").getRegex(), def: /^ *\[([^\]]+)\]: *<?([^\s>]+)>?(?: +(["(][^\n]+[")]))? *(?:\n+|$)/, heading: /^(#{1,6})(.*)(?:\n+|$)/, fences: Te, lheading: /^(.+?)\n {0,3}(=+|-+) *(?:\n+|$)/, paragraph: E(hn).replace("hr", Qe).replace("heading", ` *#{1,6} *[^
]`).replace("lheading", Sr).replace("|table", "").replace("blockquote", " {0,3}>").replace("|fences", "").replace("|list", "").replace("|html", "").replace("|tag", "").getRegex() }, ni = /^\\([!"#$%&'()*+,\-./:;<=>?@\[\]\\^_`{|}~])/, ri = /^(`+)([^`]|[^`][\s\S]*?[^`])\1(?!`)/, Rr = /^( {2,}|\\)\n(?!\s*$)/, si = /^(`+|[^`])(?:(?= {2,}\n)|[\s\S]*?(?:(?=[\\<!\[`*_]|\b_|$)|[^ ](?= {2,}\n)))/, De = /[\p{P}\p{S}]/u, Tt = /[\s\p{P}\p{S}]/u, mn = /[^\s\p{P}\p{S}]/u, ii = E(/^((?![*_])punctSpace)/, "u").replace(/punctSpace/g, Tt).getRegex(), Lr = /(?!~)[\p{P}\p{S}]/u, ai = /(?!~)[\s\p{P}\p{S}]/u, oi = /(?:[^\s\p{P}\p{S}]|~)/u, li = E(/link|precode-code|html/, "g").replace("link", /\[(?:[^\[\]`]|(?<a>`+)[^`]+\k<a>(?!`))*?\]\((?:\\[\s\S]|[^\\\(\)]|\((?:\\[\s\S]|[^\\\(\)])*\))*\)/).replace("precode-", Us ? "(?<!`)()" : "(^^|[^`])").replace("code", /(?<b>`+)[^`]+\k<b>(?!`)/).replace("html", /<(?! )[^<>]*?>/).getRegex(), Or = /^(?:\*+(?:((?!\*)punct)|([^\s*]))?)|^_+(?:((?!_)punct)|([^\s_]))?/, ci = E(Or, "u").replace(/punct/g, De).getRegex(), ui = E(Or, "u").replace(/punct/g, Lr).getRegex(), Cr = "^[^_*]*?__[^_*]*?\\*[^_*]*?(?=__)|[^*]+(?=[^*])|(?!\\*)punct(\\*+)(?=[\\s]|$)|notPunctSpace(\\*+)(?!\\*)(?=punctSpace|$)|(?!\\*)punctSpace(\\*+)(?=notPunctSpace)|[\\s](\\*+)(?!\\*)(?=punct)|(?!\\*)punct(\\*+)(?!\\*)(?=punct)|notPunctSpace(\\*+)(?=notPunctSpace)", hi = E(Cr, "gu").replace(/notPunctSpace/g, mn).replace(/punctSpace/g, Tt).replace(/punct/g, De).getRegex(), pi = E(Cr, "gu").replace(/notPunctSpace/g, oi).replace(/punctSpace/g, ai).replace(/punct/g, Lr).getRegex(), fi = E("^[^_*]*?\\*\\*[^_*]*?_[^_*]*?(?=\\*\\*)|[^_]+(?=[^_])|(?!_)punct(_+)(?=[\\s]|$)|notPunctSpace(_+)(?!_)(?=punctSpace|$)|(?!_)punctSpace(_+)(?=notPunctSpace)|[\\s](_+)(?!_)(?=punct)|(?!_)punct(_+)(?!_)(?=punct)", "gu").replace(/notPunctSpace/g, mn).replace(/punctSpace/g, Tt).replace(/punct/g, De).getRegex(), di = E(/^~~?(?:((?!~)punct)|[^\s~])/, "u").replace(/punct/g, De).getRegex(), mi = "^[^~]+(?=[^~])|(?!~)punct(~~?)(?=[\\s]|$)|notPunctSpace(~~?)(?!~)(?=punctSpace|$)|(?!~)punctSpace(~~?)(?=notPunctSpace)|[\\s](~~?)(?!~)(?=punct)|(?!~)punct(~~?)(?!~)(?=punct)|notPunctSpace(~~?)(?=notPunctSpace)", gi = E(mi, "gu").replace(/notPunctSpace/g, mn).replace(/punctSpace/g, Tt).replace(/punct/g, De).getRegex(), bi = E(/\\(punct)/, "gu").replace(/punct/g, De).getRegex(), _i = E(/^<(scheme:[^\s\x00-\x1f<>]*|email)>/).replace("scheme", /[a-zA-Z][a-zA-Z0-9+.-]{1,31}/).replace("email", /[a-zA-Z0-9.!#$%&'*+/=?^_`{|}~-]+(@)[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?(?:\.[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?)+(?![-_])/).getRegex(), ki = E(fn).replace("(?:-->|$)", "-->").getRegex(), wi = E("^comment|^</[a-zA-Z][\\w:-]*\\s*>|^<[a-zA-Z][\\w-]*(?:attribute)*?\\s*/?>|^<\\?[\\s\\S]*?\\?>|^<![a-zA-Z]+\\s[\\s\\S]*?>|^<!\\[CDATA\\[[\\s\\S]*?\\]\\]>").replace("comment", ki).replace("attribute", /\s+[a-zA-Z:_][\w.:-]*(?:\s*=\s*"[^"]*"|\s*=\s*'[^']*'|\s*=\s*[^\s"'=<>`]+)?/).getRegex(), bt = /(?:\[(?:\\[\s\S]|[^\[\]\\])*\]|\\[\s\S]|`+(?!`)[^`]*?`+(?!`)|``+(?=\])|[^\[\]\\`])*?/, yi = E(/^!?\[(label)\]\(\s*(href)(?:(?:[ \t]+(?:\n[ \t]*)?|\n[ \t]*)(title))?\s*\)/).replace("label", bt).replace("href", /<(?:\\.|[^\n<>\\])+>|[^ \t\n\x00-\x1f]+|(?=\))/).replace("title", /"(?:\\"?|[^"\\])*"|'(?:\\'?|[^'\\])*'|\((?:\\\)?|[^)\\])*\)/).getRegex(), Pr = E(/^!?\[(label)\]\[(ref)\]/).replace("label", bt).replace("ref", pn).getRegex(), Mr = E(/^!?\[(ref)\](?:\[\])?/).replace("ref", pn).getRegex(), xi = E("reflink|nolink(?!\\()", "g").replace("reflink", Pr).replace("nolink", Mr).getRegex(), Jn = /[hH][tT][tT][pP][sS]?|[fF][tT][pP]/, gn = { _backpedal: Te, anyPunctuation: bi, autolink: _i, blockSkip: li, br: Rr, code: ri, del: Te, delLDelim: Te, delRDelim: Te, emStrongLDelim: ci, emStrongRDelimAst: hi, emStrongRDelimUnd: fi, escape: ni, link: yi, nolink: Mr, punctuation: ii, reflink: Pr, reflinkSearch: xi, tag: wi, text: si, url: Te }, Ti = { ...gn, link: E(/^!?\[(label)\]\((.*?)\)/).replace("label", bt).getRegex(), reflink: E(/^!?\[(label)\]\s*\[([^\]]*)\]/).replace("label", bt).getRegex() }, sn = { ...gn, emStrongRDelimAst: pi, emStrongLDelim: ui, delLDelim: di, delRDelim: gi, url: E(/^((?:protocol):\/\/|www\.)(?:[a-zA-Z0-9\-]+\.?)+[^\s<]*|^email/).replace("protocol", Jn).replace("email", /[A-Za-z0-9._+-]+(@)[a-zA-Z0-9-_]+(?:\.[a-zA-Z0-9-_]*[a-zA-Z0-9])+(?![-_])/).getRegex(), _backpedal: /(?:[^?!.,:;*_'"~()&]+|\([^)]*\)|&(?![a-zA-Z0-9]+;$)|[?!.,:;*_'"~)]+(?!$))+/, del: /^(~~?)(?=[^\s~])((?:\\[\s\S]|[^\\])*?(?:\\[\s\S]|[^\s~\\]))\1(?=[^~]|$)/, text: E(/^(`+|~+|[^`~])(?:(?=[`~])|(?= {2,}\n)|(?=[a-zA-Z0-9.!#$%&'*+\/=?_`{\|}~-]+@)|[\s\S]*?(?:(?=[\\<!\[`*~_]|\b_|protocol:\/\/|www\.|$)|[^ ](?= {2,}\n)|[^a-zA-Z0-9.!#$%&'*+\/=?_`{\|}~-](?=[a-zA-Z0-9.!#$%&'*+\/=?_`{\|}~-]+@)))/).replace("protocol", Jn).getRegex() }, Ei = { ...sn, br: E(Rr).replace("{2,}", "*").getRegex(), text: E(sn.text).replace("\\b_", "\\b_| {2,}\\n").replace(/\{2,\}/g, "*").getRegex() }, dt = { normal: dn, gfm: ei, pedantic: ti }, He = { normal: gn, gfm: sn, breaks: Ei, pedantic: Ti }, vi = { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }, er = (s) => vi[s];
function ie(s, e) {
  if (e) {
    if (j.escapeTest.test(s)) return s.replace(j.escapeReplace, er);
  } else if (j.escapeTestNoEncode.test(s)) return s.replace(j.escapeReplaceNoEncode, er);
  return s;
}
function tr(s) {
  try {
    s = encodeURI(s).replace(j.percentDecode, "%");
  } catch {
    return null;
  }
  return s;
}
function nr(s, e) {
  var a;
  let t = s.replace(j.findPipe, (c, h, o) => {
    let m = !1, d = h;
    for (; --d >= 0 && o[d] === "\\"; ) m = !m;
    return m ? "|" : " |";
  }), n = t.split(j.splitPipe), r = 0;
  if (n[0].trim() || n.shift(), n.length > 0 && !((a = n.at(-1)) != null && a.trim()) && n.pop(), e) if (n.length > e) n.splice(e);
  else for (; n.length < e; ) n.push("");
  for (; r < n.length; r++) n[r] = n[r].trim().replace(j.slashPipe, "|");
  return n;
}
function de(s, e, t) {
  let n = s.length;
  if (n === 0) return "";
  let r = 0;
  for (; r < n && s.charAt(n - r - 1) === e; )
    r++;
  return s.slice(0, n - r);
}
function rr(s) {
  let e = s.split(`
`), t = e.length - 1;
  for (; t >= 0 && j.blankLine.test(e[t]); ) t--;
  return e.length - t <= 2 ? s : e.slice(0, t + 1).join(`
`);
}
function Si(s, e) {
  if (s.indexOf(e[1]) === -1) return -1;
  let t = 0;
  for (let n = 0; n < s.length; n++) if (s[n] === "\\") n++;
  else if (s[n] === e[0]) t++;
  else if (s[n] === e[1] && (t--, t < 0)) return n;
  return t > 0 ? -2 : -1;
}
function Ai(s, e = 0) {
  let t = e, n = "";
  for (let r of s) if (r === "	") {
    let a = 4 - t % 4;
    n += " ".repeat(a), t += a;
  } else n += r, t++;
  return n;
}
function sr(s, e, t, n, r) {
  let a = e.href, c = e.title || null, h = s[1].replace(r.other.outputLinkReplace, "$1");
  n.state.inLink = !0;
  let o = { type: s[0].charAt(0) === "!" ? "image" : "link", raw: t, href: a, title: c, text: h, tokens: n.inlineTokens(h) };
  return n.state.inLink = !1, o;
}
function Ri(s, e, t) {
  let n = s.match(t.other.indentCodeCompensation);
  if (n === null) return e;
  let r = n[1];
  return e.split(`
`).map((a) => {
    let c = a.match(t.other.beginningSpace);
    if (c === null) return a;
    let [h] = c;
    return h.length >= r.length ? a.slice(r.length) : a;
  }).join(`
`);
}
var _t = class {
  constructor(s) {
    b(this, "options");
    b(this, "rules");
    b(this, "lexer");
    this.options = s || ve;
  }
  space(s) {
    let e = this.rules.block.newline.exec(s);
    if (e && e[0].length > 0) return { type: "space", raw: e[0] };
  }
  code(s) {
    let e = this.rules.block.code.exec(s);
    if (e) {
      let t = this.options.pedantic ? e[0] : rr(e[0]), n = t.replace(this.rules.other.codeRemoveIndent, "");
      return { type: "code", raw: t, codeBlockStyle: "indented", text: n };
    }
  }
  fences(s) {
    let e = this.rules.block.fences.exec(s);
    if (e) {
      let t = e[0], n = Ri(t, e[3] || "", this.rules);
      return { type: "code", raw: t, lang: e[2] ? e[2].trim().replace(this.rules.inline.anyPunctuation, "$1") : e[2], text: n };
    }
  }
  heading(s) {
    let e = this.rules.block.heading.exec(s);
    if (e) {
      let t = e[2].trim();
      if (this.rules.other.endingHash.test(t)) {
        let n = de(t, "#");
        (this.options.pedantic || !n || this.rules.other.endingSpaceChar.test(n)) && (t = n.trim());
      }
      return { type: "heading", raw: de(e[0], `
`), depth: e[1].length, text: t, tokens: this.lexer.inline(t) };
    }
  }
  hr(s) {
    let e = this.rules.block.hr.exec(s);
    if (e) return { type: "hr", raw: de(e[0], `
`) };
  }
  blockquote(s) {
    let e = this.rules.block.blockquote.exec(s);
    if (e) {
      let t = de(e[0], `
`).split(`
`), n = "", r = "", a = [];
      for (; t.length > 0; ) {
        let c = !1, h = [], o;
        for (o = 0; o < t.length; o++) if (this.rules.other.blockquoteStart.test(t[o])) h.push(t[o]), c = !0;
        else if (!c) h.push(t[o]);
        else break;
        t = t.slice(o);
        let m = h.join(`
`), d = m.replace(this.rules.other.blockquoteSetextReplace, `
    $1`).replace(this.rules.other.blockquoteSetextReplace2, "");
        n = n ? `${n}
${m}` : m, r = r ? `${r}
${d}` : d;
        let _ = this.lexer.state.top;
        if (this.lexer.state.top = !0, this.lexer.blockTokens(d, a, !0), this.lexer.state.top = _, t.length === 0) break;
        let f = a.at(-1);
        if ((f == null ? void 0 : f.type) === "code") break;
        if ((f == null ? void 0 : f.type) === "blockquote") {
          let T = f, x = T.raw + `
` + t.join(`
`), M = this.blockquote(x);
          a[a.length - 1] = M, n = n.substring(0, n.length - T.raw.length) + M.raw, r = r.substring(0, r.length - T.text.length) + M.text;
          break;
        } else if ((f == null ? void 0 : f.type) === "list") {
          let T = f, x = T.raw + `
` + t.join(`
`), M = this.list(x);
          a[a.length - 1] = M, n = n.substring(0, n.length - f.raw.length) + M.raw, r = r.substring(0, r.length - T.raw.length) + M.raw, t = x.substring(a.at(-1).raw.length).split(`
`);
          continue;
        }
      }
      return { type: "blockquote", raw: n, tokens: a, text: r };
    }
  }
  list(s) {
    let e = this.rules.block.list.exec(s);
    if (e) {
      let t = e[1].trim(), n = t.length > 1, r = { type: "list", raw: "", ordered: n, start: n ? +t.slice(0, -1) : "", loose: !1, items: [] };
      t = n ? `\\d{1,9}\\${t.slice(-1)}` : `\\${t}`, this.options.pedantic && (t = n ? t : "[*+-]");
      let a = this.rules.other.listItemRegex(t), c = !1;
      for (; s; ) {
        let o = !1, m = "", d = "";
        if (!(e = a.exec(s)) || this.rules.block.hr.test(s)) break;
        m = e[0], s = s.substring(m.length);
        let _ = Ai(e[2].split(`
`, 1)[0], e[1].length), f = s.split(`
`, 1)[0], T = !_.trim(), x = 0;
        if (this.options.pedantic ? (x = 2, d = _.trimStart()) : T ? x = e[1].length + 1 : (x = _.search(this.rules.other.nonSpaceChar), x = x > 4 ? 1 : x, d = _.slice(x), x += e[1].length), T && this.rules.other.blankLine.test(f) && (m += f + `
`, s = s.substring(f.length + 1), o = !0), !o) {
          let M = this.rules.other.nextBulletRegex(x), G = this.rules.other.hrRegex(x), z = this.rules.other.fencesBeginRegex(x), F = this.rules.other.headingBeginRegex(x), Z = this.rules.other.htmlBeginRegex(x), Ie = this.rules.other.blockquoteBeginRegex(x);
          for (; s; ) {
            let ae = s.split(`
`, 1)[0], V;
            if (f = ae, this.options.pedantic ? (f = f.replace(this.rules.other.listReplaceNesting, "  "), V = f) : V = f.replace(this.rules.other.tabCharGlobal, "    "), z.test(f) || F.test(f) || Z.test(f) || Ie.test(f) || M.test(f) || G.test(f)) break;
            if (V.search(this.rules.other.nonSpaceChar) >= x || !f.trim()) d += `
` + V.slice(x);
            else {
              if (T || _.replace(this.rules.other.tabCharGlobal, "    ").search(this.rules.other.nonSpaceChar) >= 4 || z.test(_) || F.test(_) || G.test(_)) break;
              d += `
` + f;
            }
            T = !f.trim(), m += ae + `
`, s = s.substring(ae.length + 1), _ = V.slice(x);
          }
        }
        r.loose || (c ? r.loose = !0 : this.rules.other.doubleBlankLine.test(m) && (c = !0)), r.items.push({ type: "list_item", raw: m, task: !!this.options.gfm && this.rules.other.listIsTask.test(d), loose: !1, text: d, tokens: [] }), r.raw += m;
      }
      let h = r.items.at(-1);
      if (h) h.raw = h.raw.trimEnd(), h.text = h.text.trimEnd();
      else return;
      r.raw = r.raw.trimEnd();
      for (let o of r.items) {
        this.lexer.state.top = !1, o.tokens = this.lexer.blockTokens(o.text, []);
        let m = o.tokens[0];
        if (o.task && ((m == null ? void 0 : m.type) === "text" || (m == null ? void 0 : m.type) === "paragraph")) {
          o.text = o.text.replace(this.rules.other.listReplaceTask, ""), m.raw = m.raw.replace(this.rules.other.listReplaceTask, ""), m.text = m.text.replace(this.rules.other.listReplaceTask, "");
          for (let _ = this.lexer.inlineQueue.length - 1; _ >= 0; _--) if (this.rules.other.listIsTask.test(this.lexer.inlineQueue[_].src)) {
            this.lexer.inlineQueue[_].src = this.lexer.inlineQueue[_].src.replace(this.rules.other.listReplaceTask, "");
            break;
          }
          let d = this.rules.other.listTaskCheckbox.exec(o.raw);
          if (d) {
            let _ = { type: "checkbox", raw: d[0] + " ", checked: d[0] !== "[ ]" };
            o.checked = _.checked, r.loose ? o.tokens[0] && ["paragraph", "text"].includes(o.tokens[0].type) && "tokens" in o.tokens[0] && o.tokens[0].tokens ? (o.tokens[0].raw = _.raw + o.tokens[0].raw, o.tokens[0].text = _.raw + o.tokens[0].text, o.tokens[0].tokens.unshift(_)) : o.tokens.unshift({ type: "paragraph", raw: _.raw, text: _.raw, tokens: [_] }) : o.tokens.unshift(_);
          }
        } else o.task && (o.task = !1);
        if (!r.loose) {
          let d = o.tokens.filter((f) => f.type === "space"), _ = d.length > 0 && d.some((f) => this.rules.other.anyLine.test(f.raw));
          r.loose = _;
        }
      }
      if (r.loose) for (let o of r.items) {
        o.loose = !0;
        for (let m of o.tokens) m.type === "text" && (m.type = "paragraph");
      }
      return r;
    }
  }
  html(s) {
    let e = this.rules.block.html.exec(s);
    if (e) {
      let t = rr(e[0]);
      return { type: "html", block: !0, raw: t, pre: e[1] === "pre" || e[1] === "script" || e[1] === "style", text: t };
    }
  }
  def(s) {
    let e = this.rules.block.def.exec(s);
    if (e) {
      let t = e[1].toLowerCase().replace(this.rules.other.multipleSpaceGlobal, " "), n = e[2] ? e[2].replace(this.rules.other.hrefBrackets, "$1").replace(this.rules.inline.anyPunctuation, "$1") : "", r = e[3] ? e[3].substring(1, e[3].length - 1).replace(this.rules.inline.anyPunctuation, "$1") : e[3];
      return { type: "def", tag: t, raw: de(e[0], `
`), href: n, title: r };
    }
  }
  table(s) {
    var c;
    let e = this.rules.block.table.exec(s);
    if (!e || !this.rules.other.tableDelimiter.test(e[2])) return;
    let t = nr(e[1]), n = e[2].replace(this.rules.other.tableAlignChars, "").split("|"), r = (c = e[3]) != null && c.trim() ? e[3].replace(this.rules.other.tableRowBlankLine, "").split(`
`) : [], a = { type: "table", raw: de(e[0], `
`), header: [], align: [], rows: [] };
    if (t.length === n.length) {
      for (let h of n) this.rules.other.tableAlignRight.test(h) ? a.align.push("right") : this.rules.other.tableAlignCenter.test(h) ? a.align.push("center") : this.rules.other.tableAlignLeft.test(h) ? a.align.push("left") : a.align.push(null);
      for (let h = 0; h < t.length; h++) a.header.push({ text: t[h], tokens: this.lexer.inline(t[h]), header: !0, align: a.align[h] });
      for (let h of r) a.rows.push(nr(h, a.header.length).map((o, m) => ({ text: o, tokens: this.lexer.inline(o), header: !1, align: a.align[m] })));
      return a;
    }
  }
  lheading(s) {
    let e = this.rules.block.lheading.exec(s);
    if (e) {
      let t = e[1].trim();
      return { type: "heading", raw: de(e[0], `
`), depth: e[2].charAt(0) === "=" ? 1 : 2, text: t, tokens: this.lexer.inline(t) };
    }
  }
  paragraph(s) {
    let e = this.rules.block.paragraph.exec(s);
    if (e) {
      let t = e[1].charAt(e[1].length - 1) === `
` ? e[1].slice(0, -1) : e[1];
      return { type: "paragraph", raw: e[0], text: t, tokens: this.lexer.inline(t) };
    }
  }
  text(s) {
    let e = this.rules.block.text.exec(s);
    if (e) return { type: "text", raw: e[0], text: e[0], tokens: this.lexer.inline(e[0]) };
  }
  escape(s) {
    let e = this.rules.inline.escape.exec(s);
    if (e) return { type: "escape", raw: e[0], text: e[1] };
  }
  tag(s) {
    let e = this.rules.inline.tag.exec(s);
    if (e) return !this.lexer.state.inLink && this.rules.other.startATag.test(e[0]) ? this.lexer.state.inLink = !0 : this.lexer.state.inLink && this.rules.other.endATag.test(e[0]) && (this.lexer.state.inLink = !1), !this.lexer.state.inRawBlock && this.rules.other.startPreScriptTag.test(e[0]) ? this.lexer.state.inRawBlock = !0 : this.lexer.state.inRawBlock && this.rules.other.endPreScriptTag.test(e[0]) && (this.lexer.state.inRawBlock = !1), { type: "html", raw: e[0], inLink: this.lexer.state.inLink, inRawBlock: this.lexer.state.inRawBlock, block: !1, text: e[0] };
  }
  link(s) {
    let e = this.rules.inline.link.exec(s);
    if (e) {
      let t = e[2].trim();
      if (!this.options.pedantic && this.rules.other.startAngleBracket.test(t)) {
        if (!this.rules.other.endAngleBracket.test(t)) return;
        let a = de(t.slice(0, -1), "\\");
        if ((t.length - a.length) % 2 === 0) return;
      } else {
        let a = Si(e[2], "()");
        if (a === -2) return;
        if (a > -1) {
          let c = (e[0].indexOf("!") === 0 ? 5 : 4) + e[1].length + a;
          e[2] = e[2].substring(0, a), e[0] = e[0].substring(0, c).trim(), e[3] = "";
        }
      }
      let n = e[2], r = "";
      if (this.options.pedantic) {
        let a = this.rules.other.pedanticHrefTitle.exec(n);
        a && (n = a[1], r = a[3]);
      } else r = e[3] ? e[3].slice(1, -1) : "";
      return n = n.trim(), this.rules.other.startAngleBracket.test(n) && (this.options.pedantic && !this.rules.other.endAngleBracket.test(t) ? n = n.slice(1) : n = n.slice(1, -1)), sr(e, { href: n && n.replace(this.rules.inline.anyPunctuation, "$1"), title: r && r.replace(this.rules.inline.anyPunctuation, "$1") }, e[0], this.lexer, this.rules);
    }
  }
  reflink(s, e) {
    let t;
    if ((t = this.rules.inline.reflink.exec(s)) || (t = this.rules.inline.nolink.exec(s))) {
      let n = (t[2] || t[1]).replace(this.rules.other.multipleSpaceGlobal, " "), r = e[n.toLowerCase()];
      if (!r) {
        let a = t[0].charAt(0);
        return { type: "text", raw: a, text: a };
      }
      return sr(t, r, t[0], this.lexer, this.rules);
    }
  }
  emStrong(s, e, t = "") {
    let n = this.rules.inline.emStrongLDelim.exec(s);
    if (!(!n || !n[1] && !n[2] && !n[3] && !n[4] || n[4] && t.match(this.rules.other.unicodeAlphaNumeric)) && (!(n[1] || n[3]) || !t || this.rules.inline.punctuation.exec(t))) {
      let r = [...n[0]].length - 1, a, c, h = r, o = 0, m = n[0][0] === "*" ? this.rules.inline.emStrongRDelimAst : this.rules.inline.emStrongRDelimUnd;
      for (m.lastIndex = 0, e = e.slice(-1 * s.length + r); (n = m.exec(e)) !== null; ) {
        if (a = n[1] || n[2] || n[3] || n[4] || n[5] || n[6], !a) continue;
        if (c = [...a].length, n[3] || n[4]) {
          h += c;
          continue;
        } else if ((n[5] || n[6]) && r % 3 && !((r + c) % 3)) {
          o += c;
          continue;
        }
        if (h -= c, h > 0) continue;
        c = Math.min(c, c + h + o);
        let d = [...n[0]][0].length, _ = s.slice(0, r + n.index + d + c);
        if (Math.min(r, c) % 2) {
          let T = _.slice(1, -1);
          return { type: "em", raw: _, text: T, tokens: this.lexer.inlineTokens(T) };
        }
        let f = _.slice(2, -2);
        return { type: "strong", raw: _, text: f, tokens: this.lexer.inlineTokens(f) };
      }
    }
  }
  codespan(s) {
    let e = this.rules.inline.code.exec(s);
    if (e) {
      let t = e[2].replace(this.rules.other.newLineCharGlobal, " "), n = this.rules.other.nonSpaceChar.test(t), r = this.rules.other.startingSpaceChar.test(t) && this.rules.other.endingSpaceChar.test(t);
      return n && r && (t = t.substring(1, t.length - 1)), { type: "codespan", raw: e[0], text: t };
    }
  }
  br(s) {
    let e = this.rules.inline.br.exec(s);
    if (e) return { type: "br", raw: e[0] };
  }
  del(s, e, t = "") {
    let n = this.rules.inline.delLDelim.exec(s);
    if (n && (!n[1] || !t || this.rules.inline.punctuation.exec(t))) {
      let r = [...n[0]].length - 1, a, c, h = r, o = this.rules.inline.delRDelim;
      for (o.lastIndex = 0, e = e.slice(-1 * s.length + r); (n = o.exec(e)) !== null; ) {
        if (a = n[1] || n[2] || n[3] || n[4] || n[5] || n[6], !a || (c = [...a].length, c !== r)) continue;
        if (n[3] || n[4]) {
          h += c;
          continue;
        }
        if (h -= c, h > 0) continue;
        c = Math.min(c, c + h);
        let m = [...n[0]][0].length, d = s.slice(0, r + n.index + m + c), _ = d.slice(r, -r);
        return { type: "del", raw: d, text: _, tokens: this.lexer.inlineTokens(_) };
      }
    }
  }
  autolink(s) {
    let e = this.rules.inline.autolink.exec(s);
    if (e) {
      let t, n;
      return e[2] === "@" ? (t = e[1], n = "mailto:" + t) : (t = e[1], n = t), { type: "link", raw: e[0], text: t, href: n, tokens: [{ type: "text", raw: t, text: t }] };
    }
  }
  url(s) {
    var t;
    let e;
    if (e = this.rules.inline.url.exec(s)) {
      let n, r;
      if (e[2] === "@") n = e[0], r = "mailto:" + n;
      else {
        let a;
        do
          a = e[0], e[0] = ((t = this.rules.inline._backpedal.exec(e[0])) == null ? void 0 : t[0]) ?? "";
        while (a !== e[0]);
        n = e[0], e[1] === "www." ? r = "http://" + e[0] : r = e[0];
      }
      return { type: "link", raw: e[0], text: n, href: r, tokens: [{ type: "text", raw: n, text: n }] };
    }
  }
  inlineText(s) {
    let e = this.rules.inline.text.exec(s);
    if (e) {
      let t = this.lexer.state.inRawBlock;
      return { type: "text", raw: e[0], text: e[0], escaped: t };
    }
  }
}, Q = class an {
  constructor(e) {
    b(this, "tokens");
    b(this, "options");
    b(this, "state");
    b(this, "inlineQueue");
    b(this, "tokenizer");
    this.tokens = [], this.tokens.links = /* @__PURE__ */ Object.create(null), this.options = e || ve, this.options.tokenizer = this.options.tokenizer || new _t(), this.tokenizer = this.options.tokenizer, this.tokenizer.options = this.options, this.tokenizer.lexer = this, this.inlineQueue = [], this.state = { inLink: !1, inRawBlock: !1, top: !0 };
    let t = { other: j, block: dt.normal, inline: He.normal };
    this.options.pedantic ? (t.block = dt.pedantic, t.inline = He.pedantic) : this.options.gfm && (t.block = dt.gfm, this.options.breaks ? t.inline = He.breaks : t.inline = He.gfm), this.tokenizer.rules = t;
  }
  static get rules() {
    return { block: dt, inline: He };
  }
  static lex(e, t) {
    return new an(t).lex(e);
  }
  static lexInline(e, t) {
    return new an(t).inlineTokens(e);
  }
  lex(e) {
    e = e.replace(j.carriageReturn, `
`), this.blockTokens(e, this.tokens);
    for (let t = 0; t < this.inlineQueue.length; t++) {
      let n = this.inlineQueue[t];
      this.inlineTokens(n.src, n.tokens);
    }
    return this.inlineQueue = [], this.tokens;
  }
  blockTokens(e, t = [], n = !1) {
    var a, c, h;
    this.tokenizer.lexer = this, this.options.pedantic && (e = e.replace(j.tabCharGlobal, "    ").replace(j.spaceLine, ""));
    let r = 1 / 0;
    for (; e; ) {
      if (e.length < r) r = e.length;
      else {
        this.infiniteLoopError(e.charCodeAt(0));
        break;
      }
      let o;
      if ((c = (a = this.options.extensions) == null ? void 0 : a.block) != null && c.some((d) => (o = d.call({ lexer: this }, e, t)) ? (e = e.substring(o.raw.length), t.push(o), !0) : !1)) continue;
      if (o = this.tokenizer.space(e)) {
        e = e.substring(o.raw.length);
        let d = t.at(-1);
        o.raw.length === 1 && d !== void 0 ? d.raw += `
` : t.push(o);
        continue;
      }
      if (o = this.tokenizer.code(e)) {
        e = e.substring(o.raw.length);
        let d = t.at(-1);
        (d == null ? void 0 : d.type) === "paragraph" || (d == null ? void 0 : d.type) === "text" ? (d.raw += (d.raw.endsWith(`
`) ? "" : `
`) + o.raw, d.text += `
` + o.text, this.inlineQueue.at(-1).src = d.text) : t.push(o);
        continue;
      }
      if (o = this.tokenizer.fences(e)) {
        e = e.substring(o.raw.length), t.push(o);
        continue;
      }
      if (o = this.tokenizer.heading(e)) {
        e = e.substring(o.raw.length), t.push(o);
        continue;
      }
      if (o = this.tokenizer.hr(e)) {
        e = e.substring(o.raw.length), t.push(o);
        continue;
      }
      if (o = this.tokenizer.blockquote(e)) {
        e = e.substring(o.raw.length), t.push(o);
        continue;
      }
      if (o = this.tokenizer.list(e)) {
        e = e.substring(o.raw.length), t.push(o);
        continue;
      }
      if (o = this.tokenizer.html(e)) {
        e = e.substring(o.raw.length), t.push(o);
        continue;
      }
      if (o = this.tokenizer.def(e)) {
        e = e.substring(o.raw.length);
        let d = t.at(-1);
        (d == null ? void 0 : d.type) === "paragraph" || (d == null ? void 0 : d.type) === "text" ? (d.raw += (d.raw.endsWith(`
`) ? "" : `
`) + o.raw, d.text += `
` + o.raw, this.inlineQueue.at(-1).src = d.text) : this.tokens.links[o.tag] || (this.tokens.links[o.tag] = { href: o.href, title: o.title }, t.push(o));
        continue;
      }
      if (o = this.tokenizer.table(e)) {
        e = e.substring(o.raw.length), t.push(o);
        continue;
      }
      if (o = this.tokenizer.lheading(e)) {
        e = e.substring(o.raw.length), t.push(o);
        continue;
      }
      let m = e;
      if ((h = this.options.extensions) != null && h.startBlock) {
        let d = 1 / 0, _ = e.slice(1), f;
        this.options.extensions.startBlock.forEach((T) => {
          f = T.call({ lexer: this }, _), typeof f == "number" && f >= 0 && (d = Math.min(d, f));
        }), d < 1 / 0 && d >= 0 && (m = e.substring(0, d + 1));
      }
      if (this.state.top && (o = this.tokenizer.paragraph(m))) {
        let d = t.at(-1);
        n && (d == null ? void 0 : d.type) === "paragraph" ? (d.raw += (d.raw.endsWith(`
`) ? "" : `
`) + o.raw, d.text += `
` + o.text, this.inlineQueue.pop(), this.inlineQueue.at(-1).src = d.text) : t.push(o), n = m.length !== e.length, e = e.substring(o.raw.length);
        continue;
      }
      if (o = this.tokenizer.text(e)) {
        e = e.substring(o.raw.length);
        let d = t.at(-1);
        (d == null ? void 0 : d.type) === "text" ? (d.raw += (d.raw.endsWith(`
`) ? "" : `
`) + o.raw, d.text += `
` + o.text, this.inlineQueue.pop(), this.inlineQueue.at(-1).src = d.text) : t.push(o);
        continue;
      }
      if (e) {
        this.infiniteLoopError(e.charCodeAt(0));
        break;
      }
    }
    return this.state.top = !0, t;
  }
  inline(e, t = []) {
    return this.inlineQueue.push({ src: e, tokens: t }), t;
  }
  inlineTokens(e, t = []) {
    var h, o, m, d, _;
    this.tokenizer.lexer = this;
    let n = e;
    if (this.tokens.links) {
      let f = Object.keys(this.tokens.links);
      f.length > 0 && (n = n.replace(this.tokenizer.rules.inline.reflinkSearch, (T) => f.includes(T.slice(T.lastIndexOf("[") + 1, -1)) ? "[" + "a".repeat(T.length - 2) + "]" : T));
    }
    n = n.replace(this.tokenizer.rules.inline.anyPunctuation, "++"), n = n.replace(this.tokenizer.rules.inline.blockSkip, (f, T, x) => {
      let M = x ? x.length : 0;
      return f.slice(0, M) + "[" + "a".repeat(f.length - M - 2) + "]";
    }), n = ((o = (h = this.options.hooks) == null ? void 0 : h.emStrongMask) == null ? void 0 : o.call({ lexer: this }, n)) ?? n;
    let r = !1, a = "", c = 1 / 0;
    for (; e; ) {
      if (e.length < c) c = e.length;
      else {
        this.infiniteLoopError(e.charCodeAt(0));
        break;
      }
      r || (a = ""), r = !1;
      let f;
      if ((d = (m = this.options.extensions) == null ? void 0 : m.inline) != null && d.some((x) => (f = x.call({ lexer: this }, e, t)) ? (e = e.substring(f.raw.length), t.push(f), !0) : !1)) continue;
      if (f = this.tokenizer.escape(e)) {
        e = e.substring(f.raw.length), t.push(f);
        continue;
      }
      if (f = this.tokenizer.tag(e)) {
        e = e.substring(f.raw.length), t.push(f);
        continue;
      }
      if (f = this.tokenizer.link(e)) {
        e = e.substring(f.raw.length), t.push(f);
        continue;
      }
      if (f = this.tokenizer.reflink(e, this.tokens.links)) {
        e = e.substring(f.raw.length);
        let x = t.at(-1);
        f.type === "text" && (x == null ? void 0 : x.type) === "text" ? (x.raw += f.raw, x.text += f.text) : t.push(f);
        continue;
      }
      if (f = this.tokenizer.emStrong(e, n, a)) {
        e = e.substring(f.raw.length), t.push(f);
        continue;
      }
      if (f = this.tokenizer.codespan(e)) {
        e = e.substring(f.raw.length), t.push(f);
        continue;
      }
      if (f = this.tokenizer.br(e)) {
        e = e.substring(f.raw.length), t.push(f);
        continue;
      }
      if (f = this.tokenizer.del(e, n, a)) {
        e = e.substring(f.raw.length), t.push(f);
        continue;
      }
      if (f = this.tokenizer.autolink(e)) {
        e = e.substring(f.raw.length), t.push(f);
        continue;
      }
      if (!this.state.inLink && (f = this.tokenizer.url(e))) {
        e = e.substring(f.raw.length), t.push(f);
        continue;
      }
      let T = e;
      if ((_ = this.options.extensions) != null && _.startInline) {
        let x = 1 / 0, M = e.slice(1), G;
        this.options.extensions.startInline.forEach((z) => {
          G = z.call({ lexer: this }, M), typeof G == "number" && G >= 0 && (x = Math.min(x, G));
        }), x < 1 / 0 && x >= 0 && (T = e.substring(0, x + 1));
      }
      if (f = this.tokenizer.inlineText(T)) {
        e = e.substring(f.raw.length), f.raw.slice(-1) !== "_" && (a = f.raw.slice(-1)), r = !0;
        let x = t.at(-1);
        (x == null ? void 0 : x.type) === "text" ? (x.raw += f.raw, x.text += f.text) : t.push(f);
        continue;
      }
      if (e) {
        this.infiniteLoopError(e.charCodeAt(0));
        break;
      }
    }
    return t;
  }
  infiniteLoopError(e) {
    let t = "Infinite loop on byte: " + e;
    if (this.options.silent) console.error(t);
    else throw new Error(t);
  }
}, kt = class {
  constructor(s) {
    b(this, "options");
    b(this, "parser");
    this.options = s || ve;
  }
  space(s) {
    return "";
  }
  code({ text: s, lang: e, escaped: t }) {
    var a;
    let n = (a = (e || "").match(j.notSpaceStart)) == null ? void 0 : a[0], r = s.replace(j.endingNewline, "") + `
`;
    return n ? '<pre><code class="language-' + ie(n) + '">' + (t ? r : ie(r, !0)) + `</code></pre>
` : "<pre><code>" + (t ? r : ie(r, !0)) + `</code></pre>
`;
  }
  blockquote({ tokens: s }) {
    return `<blockquote>
${this.parser.parse(s)}</blockquote>
`;
  }
  html({ text: s }) {
    return s;
  }
  def(s) {
    return "";
  }
  heading({ tokens: s, depth: e }) {
    return `<h${e}>${this.parser.parseInline(s)}</h${e}>
`;
  }
  hr(s) {
    return `<hr>
`;
  }
  list(s) {
    let e = s.ordered, t = s.start, n = "";
    for (let c = 0; c < s.items.length; c++) {
      let h = s.items[c];
      n += this.listitem(h);
    }
    let r = e ? "ol" : "ul", a = e && t !== 1 ? ' start="' + t + '"' : "";
    return "<" + r + a + `>
` + n + "</" + r + `>
`;
  }
  listitem(s) {
    return `<li>${this.parser.parse(s.tokens)}</li>
`;
  }
  checkbox({ checked: s }) {
    return "<input " + (s ? 'checked="" ' : "") + 'disabled="" type="checkbox"> ';
  }
  paragraph({ tokens: s }) {
    return `<p>${this.parser.parseInline(s)}</p>
`;
  }
  table(s) {
    let e = "", t = "";
    for (let r = 0; r < s.header.length; r++) t += this.tablecell(s.header[r]);
    e += this.tablerow({ text: t });
    let n = "";
    for (let r = 0; r < s.rows.length; r++) {
      let a = s.rows[r];
      t = "";
      for (let c = 0; c < a.length; c++) t += this.tablecell(a[c]);
      n += this.tablerow({ text: t });
    }
    return n && (n = `<tbody>${n}</tbody>`), `<table>
<thead>
` + e + `</thead>
` + n + `</table>
`;
  }
  tablerow({ text: s }) {
    return `<tr>
${s}</tr>
`;
  }
  tablecell(s) {
    let e = this.parser.parseInline(s.tokens), t = s.header ? "th" : "td";
    return (s.align ? `<${t} align="${s.align}">` : `<${t}>`) + e + `</${t}>
`;
  }
  strong({ tokens: s }) {
    return `<strong>${this.parser.parseInline(s)}</strong>`;
  }
  em({ tokens: s }) {
    return `<em>${this.parser.parseInline(s)}</em>`;
  }
  codespan({ text: s }) {
    return `<code>${ie(s, !0)}</code>`;
  }
  br(s) {
    return "<br>";
  }
  del({ tokens: s }) {
    return `<del>${this.parser.parseInline(s)}</del>`;
  }
  link({ href: s, title: e, tokens: t }) {
    let n = this.parser.parseInline(t), r = tr(s);
    if (r === null) return n;
    s = r;
    let a = '<a href="' + s + '"';
    return e && (a += ' title="' + ie(e) + '"'), a += ">" + n + "</a>", a;
  }
  image({ href: s, title: e, text: t, tokens: n }) {
    n && (t = this.parser.parseInline(n, this.parser.textRenderer));
    let r = tr(s);
    if (r === null) return ie(t);
    s = r;
    let a = `<img src="${s}" alt="${ie(t)}"`;
    return e && (a += ` title="${ie(e)}"`), a += ">", a;
  }
  text(s) {
    return "tokens" in s && s.tokens ? this.parser.parseInline(s.tokens) : "escaped" in s && s.escaped ? s.text : ie(s.text);
  }
}, bn = class {
  strong({ text: s }) {
    return s;
  }
  em({ text: s }) {
    return s;
  }
  codespan({ text: s }) {
    return s;
  }
  del({ text: s }) {
    return s;
  }
  html({ text: s }) {
    return s;
  }
  text({ text: s }) {
    return s;
  }
  link({ text: s }) {
    return "" + s;
  }
  image({ text: s }) {
    return "" + s;
  }
  br() {
    return "";
  }
  checkbox({ raw: s }) {
    return s;
  }
}, J = class on {
  constructor(e) {
    b(this, "options");
    b(this, "renderer");
    b(this, "textRenderer");
    this.options = e || ve, this.options.renderer = this.options.renderer || new kt(), this.renderer = this.options.renderer, this.renderer.options = this.options, this.renderer.parser = this, this.textRenderer = new bn();
  }
  static parse(e, t) {
    return new on(t).parse(e);
  }
  static parseInline(e, t) {
    return new on(t).parseInline(e);
  }
  parse(e) {
    var n, r;
    this.renderer.parser = this;
    let t = "";
    for (let a = 0; a < e.length; a++) {
      let c = e[a];
      if ((r = (n = this.options.extensions) == null ? void 0 : n.renderers) != null && r[c.type]) {
        let o = c, m = this.options.extensions.renderers[o.type].call({ parser: this }, o);
        if (m !== !1 || !["space", "hr", "heading", "code", "table", "blockquote", "list", "html", "def", "paragraph", "text"].includes(o.type)) {
          t += m || "";
          continue;
        }
      }
      let h = c;
      switch (h.type) {
        case "space": {
          t += this.renderer.space(h);
          break;
        }
        case "hr": {
          t += this.renderer.hr(h);
          break;
        }
        case "heading": {
          t += this.renderer.heading(h);
          break;
        }
        case "code": {
          t += this.renderer.code(h);
          break;
        }
        case "table": {
          t += this.renderer.table(h);
          break;
        }
        case "blockquote": {
          t += this.renderer.blockquote(h);
          break;
        }
        case "list": {
          t += this.renderer.list(h);
          break;
        }
        case "checkbox": {
          t += this.renderer.checkbox(h);
          break;
        }
        case "html": {
          t += this.renderer.html(h);
          break;
        }
        case "def": {
          t += this.renderer.def(h);
          break;
        }
        case "paragraph": {
          t += this.renderer.paragraph(h);
          break;
        }
        case "text": {
          t += this.renderer.text(h);
          break;
        }
        default: {
          let o = 'Token with "' + h.type + '" type was not found.';
          if (this.options.silent) return console.error(o), "";
          throw new Error(o);
        }
      }
    }
    return t;
  }
  parseInline(e, t = this.renderer) {
    var r, a;
    this.renderer.parser = this;
    let n = "";
    for (let c = 0; c < e.length; c++) {
      let h = e[c];
      if ((a = (r = this.options.extensions) == null ? void 0 : r.renderers) != null && a[h.type]) {
        let m = this.options.extensions.renderers[h.type].call({ parser: this }, h);
        if (m !== !1 || !["escape", "html", "link", "image", "strong", "em", "codespan", "br", "del", "text"].includes(h.type)) {
          n += m || "";
          continue;
        }
      }
      let o = h;
      switch (o.type) {
        case "escape": {
          n += t.text(o);
          break;
        }
        case "html": {
          n += t.html(o);
          break;
        }
        case "link": {
          n += t.link(o);
          break;
        }
        case "image": {
          n += t.image(o);
          break;
        }
        case "checkbox": {
          n += t.checkbox(o);
          break;
        }
        case "strong": {
          n += t.strong(o);
          break;
        }
        case "em": {
          n += t.em(o);
          break;
        }
        case "codespan": {
          n += t.codespan(o);
          break;
        }
        case "br": {
          n += t.br(o);
          break;
        }
        case "del": {
          n += t.del(o);
          break;
        }
        case "text": {
          n += t.text(o);
          break;
        }
        default: {
          let m = 'Token with "' + o.type + '" type was not found.';
          if (this.options.silent) return console.error(m), "";
          throw new Error(m);
        }
      }
    }
    return n;
  }
}, gt, Ze = (gt = class {
  constructor(s) {
    b(this, "options");
    b(this, "block");
    this.options = s || ve;
  }
  preprocess(s) {
    return s;
  }
  postprocess(s) {
    return s;
  }
  processAllTokens(s) {
    return s;
  }
  emStrongMask(s) {
    return s;
  }
  provideLexer(s = this.block) {
    return s ? Q.lex : Q.lexInline;
  }
  provideParser(s = this.block) {
    return s ? J.parse : J.parseInline;
  }
}, b(gt, "passThroughHooks", /* @__PURE__ */ new Set(["preprocess", "postprocess", "processAllTokens", "emStrongMask"])), b(gt, "passThroughHooksRespectAsync", /* @__PURE__ */ new Set(["preprocess", "postprocess", "processAllTokens"])), gt), Li = class {
  constructor(...s) {
    b(this, "defaults", cn());
    b(this, "options", this.setOptions);
    b(this, "parse", this.parseMarkdown(!0));
    b(this, "parseInline", this.parseMarkdown(!1));
    b(this, "Parser", J);
    b(this, "Renderer", kt);
    b(this, "TextRenderer", bn);
    b(this, "Lexer", Q);
    b(this, "Tokenizer", _t);
    b(this, "Hooks", Ze);
    this.use(...s);
  }
  walkTokens(s, e) {
    var n, r;
    let t = [];
    for (let a of s) switch (t = t.concat(e.call(this, a)), a.type) {
      case "table": {
        let c = a;
        for (let h of c.header) t = t.concat(this.walkTokens(h.tokens, e));
        for (let h of c.rows) for (let o of h) t = t.concat(this.walkTokens(o.tokens, e));
        break;
      }
      case "list": {
        let c = a;
        t = t.concat(this.walkTokens(c.items, e));
        break;
      }
      default: {
        let c = a;
        (r = (n = this.defaults.extensions) == null ? void 0 : n.childTokens) != null && r[c.type] ? this.defaults.extensions.childTokens[c.type].forEach((h) => {
          let o = c[h].flat(1 / 0);
          t = t.concat(this.walkTokens(o, e));
        }) : c.tokens && (t = t.concat(this.walkTokens(c.tokens, e)));
      }
    }
    return t;
  }
  use(...s) {
    let e = this.defaults.extensions || { renderers: {}, childTokens: {} };
    return s.forEach((t) => {
      let n = { ...t };
      if (n.async = this.defaults.async || n.async || !1, t.extensions && (t.extensions.forEach((r) => {
        if (!r.name) throw new Error("extension name required");
        if ("renderer" in r) {
          let a = e.renderers[r.name];
          a ? e.renderers[r.name] = function(...c) {
            let h = r.renderer.apply(this, c);
            return h === !1 && (h = a.apply(this, c)), h;
          } : e.renderers[r.name] = r.renderer;
        }
        if ("tokenizer" in r) {
          if (!r.level || r.level !== "block" && r.level !== "inline") throw new Error("extension level must be 'block' or 'inline'");
          let a = e[r.level];
          a ? a.unshift(r.tokenizer) : e[r.level] = [r.tokenizer], r.start && (r.level === "block" ? e.startBlock ? e.startBlock.push(r.start) : e.startBlock = [r.start] : r.level === "inline" && (e.startInline ? e.startInline.push(r.start) : e.startInline = [r.start]));
        }
        "childTokens" in r && r.childTokens && (e.childTokens[r.name] = r.childTokens);
      }), n.extensions = e), t.renderer) {
        let r = this.defaults.renderer || new kt(this.defaults);
        for (let a in t.renderer) {
          if (!(a in r)) throw new Error(`renderer '${a}' does not exist`);
          if (["options", "parser"].includes(a)) continue;
          let c = a, h = t.renderer[c], o = r[c];
          r[c] = (...m) => {
            let d = h.apply(r, m);
            return d === !1 && (d = o.apply(r, m)), d || "";
          };
        }
        n.renderer = r;
      }
      if (t.tokenizer) {
        let r = this.defaults.tokenizer || new _t(this.defaults);
        for (let a in t.tokenizer) {
          if (!(a in r)) throw new Error(`tokenizer '${a}' does not exist`);
          if (["options", "rules", "lexer"].includes(a)) continue;
          let c = a, h = t.tokenizer[c], o = r[c];
          r[c] = (...m) => {
            let d = h.apply(r, m);
            return d === !1 && (d = o.apply(r, m)), d;
          };
        }
        n.tokenizer = r;
      }
      if (t.hooks) {
        let r = this.defaults.hooks || new Ze();
        for (let a in t.hooks) {
          if (!(a in r)) throw new Error(`hook '${a}' does not exist`);
          if (["options", "block"].includes(a)) continue;
          let c = a, h = t.hooks[c], o = r[c];
          Ze.passThroughHooks.has(a) ? r[c] = (m) => {
            if (this.defaults.async && Ze.passThroughHooksRespectAsync.has(a)) return (async () => {
              let _ = await h.call(r, m);
              return o.call(r, _);
            })();
            let d = h.call(r, m);
            return o.call(r, d);
          } : r[c] = (...m) => {
            if (this.defaults.async) return (async () => {
              let _ = await h.apply(r, m);
              return _ === !1 && (_ = await o.apply(r, m)), _;
            })();
            let d = h.apply(r, m);
            return d === !1 && (d = o.apply(r, m)), d;
          };
        }
        n.hooks = r;
      }
      if (t.walkTokens) {
        let r = this.defaults.walkTokens, a = t.walkTokens;
        n.walkTokens = function(c) {
          let h = [];
          return h.push(a.call(this, c)), r && (h = h.concat(r.call(this, c))), h;
        };
      }
      this.defaults = { ...this.defaults, ...n };
    }), this;
  }
  setOptions(s) {
    return this.defaults = { ...this.defaults, ...s }, this;
  }
  lexer(s, e) {
    return Q.lex(s, e ?? this.defaults);
  }
  parser(s, e) {
    return J.parse(s, e ?? this.defaults);
  }
  parseMarkdown(s) {
    return (e, t) => {
      let n = { ...t }, r = { ...this.defaults, ...n }, a = this.onError(!!r.silent, !!r.async);
      if (this.defaults.async === !0 && n.async === !1) return a(new Error("marked(): The async option was set to true by an extension. Remove async: false from the parse options object to return a Promise."));
      if (typeof e > "u" || e === null) return a(new Error("marked(): input parameter is undefined or null"));
      if (typeof e != "string") return a(new Error("marked(): input parameter is of type " + Object.prototype.toString.call(e) + ", string expected"));
      if (r.hooks && (r.hooks.options = r, r.hooks.block = s), r.async) return (async () => {
        let c = r.hooks ? await r.hooks.preprocess(e) : e, h = await (r.hooks ? await r.hooks.provideLexer(s) : s ? Q.lex : Q.lexInline)(c, r), o = r.hooks ? await r.hooks.processAllTokens(h) : h;
        r.walkTokens && await Promise.all(this.walkTokens(o, r.walkTokens));
        let m = await (r.hooks ? await r.hooks.provideParser(s) : s ? J.parse : J.parseInline)(o, r);
        return r.hooks ? await r.hooks.postprocess(m) : m;
      })().catch(a);
      try {
        r.hooks && (e = r.hooks.preprocess(e));
        let c = (r.hooks ? r.hooks.provideLexer(s) : s ? Q.lex : Q.lexInline)(e, r);
        r.hooks && (c = r.hooks.processAllTokens(c)), r.walkTokens && this.walkTokens(c, r.walkTokens);
        let h = (r.hooks ? r.hooks.provideParser(s) : s ? J.parse : J.parseInline)(c, r);
        return r.hooks && (h = r.hooks.postprocess(h)), h;
      } catch (c) {
        return a(c);
      }
    };
  }
  onError(s, e) {
    return (t) => {
      if (t.message += `
Please report this to https://github.com/markedjs/marked.`, s) {
        let n = "<p>An error occurred:</p><pre>" + ie(t.message + "", !0) + "</pre>";
        return e ? Promise.resolve(n) : n;
      }
      if (e) return Promise.reject(t);
      throw t;
    };
  }
}, Ee = new Li();
function S(s, e) {
  return Ee.parse(s, e);
}
S.options = S.setOptions = function(s) {
  return Ee.setOptions(s), S.defaults = Ee.defaults, Er(S.defaults), S;
};
S.getDefaults = cn;
S.defaults = ve;
S.use = function(...s) {
  return Ee.use(...s), S.defaults = Ee.defaults, Er(S.defaults), S;
};
S.walkTokens = function(s, e) {
  return Ee.walkTokens(s, e);
};
S.parseInline = Ee.parseInline;
S.Parser = J;
S.parser = J.parse;
S.Renderer = kt;
S.TextRenderer = bn;
S.Lexer = Q;
S.lexer = Q.lex;
S.Tokenizer = _t;
S.Hooks = Ze;
S.parse = S;
S.options;
S.setOptions;
S.use;
S.walkTokens;
S.parseInline;
J.parse;
Q.lex;
/*! @license DOMPurify 3.5.1 | (c) Cure53 and other contributors | Released under the Apache license 2.0 and Mozilla Public License 2.0 | github.com/cure53/DOMPurify/blob/3.5.1/LICENSE */
function ir(s, e) {
  (e == null || e > s.length) && (e = s.length);
  for (var t = 0, n = Array(e); t < e; t++) n[t] = s[t];
  return n;
}
function Oi(s, e) {
  var t = s == null ? null : typeof Symbol < "u" && s[Symbol.iterator] || s["@@iterator"];
  if (Array.isArray(s) && (t == null || t === (typeof Symbol < "u" && [][Symbol.iterator]) || t === []["@@iterator"])) return s;
  if (t != null) {
    var n, r, a, c, h = [], o = !0, m = !1;
    try {
      if (a = (t = t.call(s)).next, e !== 0) for (; !(o = (n = a.call(t)).done) && (h.push(n.value), h.length !== e); o = !0) ;
    } catch (d) {
      m = !0, r = d;
    } finally {
      try {
        if (!o && t.return != null && (c = t.return(), Object(c) !== c)) return;
      } finally {
        if (m) throw r;
      }
    }
    return h;
  }
}
function Ci() {
  throw new TypeError(`Invalid attempt to destructure non-iterable instance.
In order to be iterable, non-array objects must have a [Symbol.iterator]() method.`);
}
/*! regenerator-runtime -- Copyright (c) 2014-present, Facebook, Inc. -- license (MIT): https://github.com/babel/babel/blob/main/packages/babel-helpers/LICENSE */
function Pi(s, e) {
  return Oi(s, e) || Mi(s, e) || Ci();
}
function Mi(s, e) {
  if (s) {
    if (typeof s == "string") return ir(s, e);
    var t = {}.toString.call(s).slice(8, -1);
    return t === "Object" && s.constructor && (t = s.constructor.name), t === "Map" || t === "Set" ? Array.from(s) : t === "Arguments" || /^(?:Ui|I)nt(?:8|16|32)(?:Clamped)?Array$/.test(t) ? ir(s, e) : void 0;
  }
}
const Dr = Object.entries, Di = Object.keys, ar = Object.setPrototypeOf, Ii = Object.isFrozen, Ir = Object.getPrototypeOf, $r = Object.getOwnPropertyDescriptor;
let N = Object.freeze, P = Object.seal, ge = Object.create, Nr = typeof Reflect < "u" && Reflect, wt = Nr.apply, ln = Nr.construct;
N || (N = function(e) {
  return e;
});
P || (P = function(e) {
  return e;
});
wt || (wt = function(e, t) {
  for (var n = arguments.length, r = new Array(n > 2 ? n - 2 : 0), a = 2; a < n; a++) r[a - 2] = arguments[a];
  return e.apply(t, r);
});
ln || (ln = function(e) {
  for (var t = arguments.length, n = new Array(t > 1 ? t - 1 : 0), r = 1; r < t; r++) n[r - 1] = arguments[r];
  return new e(...n);
});
const H = L(Array.prototype.forEach), $i = L(Array.prototype.lastIndexOf), or = L(Array.prototype.pop), Ge = L(Array.prototype.push), lr = L(Array.prototype.slice), Ni = L(Array.prototype.splice), Me = Array.isArray, Yt = _n(Set), Vt = L(Set.prototype.add), Ye = L(Set.prototype.has), zi = L(Set.prototype.delete), Fi = _n(Map), cr = L(Map.prototype.get), ur = L(Map.prototype.set), he = L(String.prototype.toLowerCase), Xt = L(String.prototype.toString), Wi = L(String.prototype.match), Ve = L(String.prototype.replace), Zt = L(String.prototype.indexOf), Ui = L(String.prototype.trim), Bi = L(Number.prototype.toString), ji = L(Boolean.prototype.toString), hr = typeof BigInt > "u" ? null : L(BigInt.prototype.toString), pr = typeof Symbol > "u" ? null : L(Symbol.prototype.toString), B = L(Object.prototype.hasOwnProperty), Xe = L(Object.prototype.toString), qi = RegExp.prototype.test, $ = function(e, t) {
  return e instanceof RegExp && (e.lastIndex = 0), wt(qi, e, [t]);
}, se = _n(TypeError);
function L(s) {
  return function(e) {
    for (var t = arguments.length, n = new Array(t > 1 ? t - 1 : 0), r = 1; r < t; r++) n[r - 1] = arguments[r];
    return wt(s, e, n);
  };
}
function _n(s) {
  return function() {
    for (var e = arguments.length, t = new Array(e), n = 0; n < e; n++) t[n] = arguments[n];
    return ln(s, t);
  };
}
function v(s, e) {
  let t = arguments.length > 2 && arguments[2] !== void 0 ? arguments[2] : he;
  if (ar && ar(s, null), !Me(e)) return s;
  let n = e.length;
  for (; n--; ) {
    let r = e[n];
    if (typeof r == "string") {
      const a = t(r);
      a !== r && (Ii(e) || (e[n] = a), r = a);
    }
    s[r] = !0;
  }
  return s;
}
function Hi(s) {
  for (let e = 0; e < s.length; e++) B(s, e) || (s[e] = null);
  return s;
}
function yt(s) {
  const e = ge(null);
  for (const n of Dr(s)) {
    var t = Pi(n, 2);
    const r = t[0], a = t[1];
    B(s, r) && (Me(a) ? e[r] = Hi(a) : a && typeof a == "object" && a.constructor === Object ? e[r] = yt(a) : e[r] = a);
  }
  return e;
}
function Ke(s) {
  const e = ge(null), t = Di(s);
  let n = t.length;
  for (; n--; ) e[t[n]] = s[t[n]];
  return e;
}
function Gi(s) {
  switch (typeof s) {
    case "string":
      return s;
    case "number":
      return Bi(s);
    case "boolean":
      return ji(s);
    case "bigint":
      return hr ? hr(s) : "0";
    case "symbol":
      return pr ? pr(s) : "Symbol()";
    case "undefined":
      return Xe(s);
    case "function":
    case "object": {
      if (s === null) return Xe(s);
      const e = s, t = X(e, "toString");
      if (typeof t == "function") {
        const n = t(e);
        return typeof n == "string" ? n : Xe(n);
      }
      return Xe(s);
    }
    default:
      return Xe(s);
  }
}
function X(s, e) {
  for (; s !== null; ) {
    const n = $r(s, e);
    if (n) {
      if (n.get) return L(n.get);
      if (typeof n.value == "function") return L(n.value);
    }
    s = Ir(s);
  }
  function t() {
    return null;
  }
  return t;
}
function Yi(s, e) {
  for (; s !== null; ) {
    const t = $r(s, e);
    if (t) return t.get ? L(t.get) : null;
    s = Ir(s);
  }
  return null;
}
function Vi(s) {
  if (!s) return !1;
  try {
    return $(s, ""), !0;
  } catch {
    return !1;
  }
}
const fr = N([
  "a",
  "abbr",
  "acronym",
  "address",
  "area",
  "article",
  "aside",
  "audio",
  "b",
  "bdi",
  "bdo",
  "big",
  "blink",
  "blockquote",
  "body",
  "br",
  "button",
  "canvas",
  "caption",
  "center",
  "cite",
  "code",
  "col",
  "colgroup",
  "content",
  "data",
  "datalist",
  "dd",
  "decorator",
  "del",
  "details",
  "dfn",
  "dialog",
  "dir",
  "div",
  "dl",
  "dt",
  "element",
  "em",
  "fieldset",
  "figcaption",
  "figure",
  "font",
  "footer",
  "form",
  "h1",
  "h2",
  "h3",
  "h4",
  "h5",
  "h6",
  "head",
  "header",
  "hgroup",
  "hr",
  "html",
  "i",
  "img",
  "input",
  "ins",
  "kbd",
  "label",
  "legend",
  "li",
  "main",
  "map",
  "mark",
  "marquee",
  "menu",
  "menuitem",
  "meter",
  "nav",
  "nobr",
  "ol",
  "optgroup",
  "option",
  "output",
  "p",
  "picture",
  "pre",
  "progress",
  "q",
  "rp",
  "rt",
  "ruby",
  "s",
  "samp",
  "search",
  "section",
  "select",
  "shadow",
  "slot",
  "small",
  "source",
  "spacer",
  "span",
  "strike",
  "strong",
  "style",
  "sub",
  "summary",
  "sup",
  "table",
  "tbody",
  "td",
  "template",
  "textarea",
  "tfoot",
  "th",
  "thead",
  "time",
  "tr",
  "track",
  "tt",
  "u",
  "ul",
  "var",
  "video",
  "wbr"
]), Kt = N([
  "svg",
  "a",
  "altglyph",
  "altglyphdef",
  "altglyphitem",
  "animatecolor",
  "animatemotion",
  "animatetransform",
  "circle",
  "clippath",
  "defs",
  "desc",
  "ellipse",
  "filter",
  "font",
  "g",
  "glyph",
  "glyphref",
  "hkern",
  "image",
  "line",
  "lineargradient",
  "marker",
  "mask",
  "metadata",
  "mpath",
  "path",
  "pattern",
  "polygon",
  "polyline",
  "radialgradient",
  "rect",
  "stop",
  "style",
  "switch",
  "symbol",
  "text",
  "textpath",
  "title",
  "tref",
  "tspan",
  "view",
  "vkern"
]), Qt = N([
  "feBlend",
  "feColorMatrix",
  "feComponentTransfer",
  "feComposite",
  "feConvolveMatrix",
  "feDiffuseLighting",
  "feDisplacementMap",
  "feDistantLight",
  "feDropShadow",
  "feFlood",
  "feFuncA",
  "feFuncB",
  "feFuncG",
  "feFuncR",
  "feGaussianBlur",
  "feImage",
  "feMerge",
  "feMergeNode",
  "feMorphology",
  "feOffset",
  "fePointLight",
  "feSpecularLighting",
  "feSpotLight",
  "feTile",
  "feTurbulence"
]), Xi = N([
  "animate",
  "color-profile",
  "cursor",
  "discard",
  "font-face",
  "font-face-format",
  "font-face-name",
  "font-face-src",
  "font-face-uri",
  "foreignobject",
  "hatch",
  "hatchpath",
  "mesh",
  "meshgradient",
  "meshpatch",
  "meshrow",
  "missing-glyph",
  "script",
  "set",
  "solidcolor",
  "unknown",
  "use"
]), Jt = N([
  "math",
  "menclose",
  "merror",
  "mfenced",
  "mfrac",
  "mglyph",
  "mi",
  "mlabeledtr",
  "mmultiscripts",
  "mn",
  "mo",
  "mover",
  "mpadded",
  "mphantom",
  "mroot",
  "mrow",
  "ms",
  "mspace",
  "msqrt",
  "mstyle",
  "msub",
  "msup",
  "msubsup",
  "mtable",
  "mtd",
  "mtext",
  "mtr",
  "munder",
  "munderover",
  "mprescripts"
]), Zi = N([
  "maction",
  "maligngroup",
  "malignmark",
  "mlongdiv",
  "mscarries",
  "mscarry",
  "msgroup",
  "mstack",
  "msline",
  "msrow",
  "semantics",
  "annotation",
  "annotation-xml",
  "mprescripts",
  "none"
]), dr = N(["#text"]), mr = N([
  "accept",
  "action",
  "align",
  "alt",
  "autocapitalize",
  "autocomplete",
  "autopictureinpicture",
  "autoplay",
  "background",
  "bgcolor",
  "border",
  "capture",
  "cellpadding",
  "cellspacing",
  "checked",
  "cite",
  "class",
  "clear",
  "color",
  "cols",
  "colspan",
  "command",
  "commandfor",
  "controls",
  "controlslist",
  "coords",
  "crossorigin",
  "datetime",
  "decoding",
  "default",
  "dir",
  "disabled",
  "disablepictureinpicture",
  "disableremoteplayback",
  "download",
  "draggable",
  "enctype",
  "enterkeyhint",
  "exportparts",
  "face",
  "for",
  "headers",
  "height",
  "hidden",
  "high",
  "href",
  "hreflang",
  "id",
  "inert",
  "inputmode",
  "integrity",
  "ismap",
  "kind",
  "label",
  "lang",
  "list",
  "loading",
  "loop",
  "low",
  "max",
  "maxlength",
  "media",
  "method",
  "min",
  "minlength",
  "multiple",
  "muted",
  "name",
  "nonce",
  "noshade",
  "novalidate",
  "nowrap",
  "open",
  "optimum",
  "part",
  "pattern",
  "placeholder",
  "playsinline",
  "popover",
  "popovertarget",
  "popovertargetaction",
  "poster",
  "preload",
  "pubdate",
  "radiogroup",
  "readonly",
  "rel",
  "required",
  "rev",
  "reversed",
  "role",
  "rows",
  "rowspan",
  "spellcheck",
  "scope",
  "selected",
  "shape",
  "size",
  "sizes",
  "slot",
  "span",
  "srclang",
  "start",
  "src",
  "srcset",
  "step",
  "style",
  "summary",
  "tabindex",
  "title",
  "translate",
  "type",
  "usemap",
  "valign",
  "value",
  "width",
  "wrap",
  "xmlns"
]), en = N([
  "accent-height",
  "accumulate",
  "additive",
  "alignment-baseline",
  "amplitude",
  "ascent",
  "attributename",
  "attributetype",
  "azimuth",
  "basefrequency",
  "baseline-shift",
  "begin",
  "bias",
  "by",
  "class",
  "clip",
  "clippathunits",
  "clip-path",
  "clip-rule",
  "color",
  "color-interpolation",
  "color-interpolation-filters",
  "color-profile",
  "color-rendering",
  "cx",
  "cy",
  "d",
  "dx",
  "dy",
  "diffuseconstant",
  "direction",
  "display",
  "divisor",
  "dominant-baseline",
  "dur",
  "edgemode",
  "elevation",
  "end",
  "exponent",
  "fill",
  "fill-opacity",
  "fill-rule",
  "filter",
  "filterunits",
  "flood-color",
  "flood-opacity",
  "font-family",
  "font-size",
  "font-size-adjust",
  "font-stretch",
  "font-style",
  "font-variant",
  "font-weight",
  "fx",
  "fy",
  "g1",
  "g2",
  "glyph-name",
  "glyphref",
  "gradientunits",
  "gradienttransform",
  "height",
  "href",
  "id",
  "image-rendering",
  "in",
  "in2",
  "intercept",
  "k",
  "k1",
  "k2",
  "k3",
  "k4",
  "kerning",
  "keypoints",
  "keysplines",
  "keytimes",
  "lang",
  "lengthadjust",
  "letter-spacing",
  "kernelmatrix",
  "kernelunitlength",
  "lighting-color",
  "local",
  "marker-end",
  "marker-mid",
  "marker-start",
  "markerheight",
  "markerunits",
  "markerwidth",
  "maskcontentunits",
  "maskunits",
  "max",
  "mask",
  "mask-type",
  "media",
  "method",
  "mode",
  "min",
  "name",
  "numoctaves",
  "offset",
  "operator",
  "opacity",
  "order",
  "orient",
  "orientation",
  "origin",
  "overflow",
  "paint-order",
  "path",
  "pathlength",
  "patterncontentunits",
  "patterntransform",
  "patternunits",
  "pointer-events",
  "points",
  "preservealpha",
  "preserveaspectratio",
  "primitiveunits",
  "r",
  "rx",
  "ry",
  "radius",
  "refx",
  "refy",
  "repeatcount",
  "repeatdur",
  "restart",
  "result",
  "rotate",
  "scale",
  "seed",
  "shape-rendering",
  "slope",
  "specularconstant",
  "specularexponent",
  "spreadmethod",
  "startoffset",
  "stddeviation",
  "stitchtiles",
  "stop-color",
  "stop-opacity",
  "stroke-dasharray",
  "stroke-dashoffset",
  "stroke-linecap",
  "stroke-linejoin",
  "stroke-miterlimit",
  "stroke-opacity",
  "stroke",
  "stroke-width",
  "style",
  "surfacescale",
  "systemlanguage",
  "tabindex",
  "tablevalues",
  "targetx",
  "targety",
  "transform",
  "transform-origin",
  "text-anchor",
  "text-decoration",
  "text-orientation",
  "text-rendering",
  "textlength",
  "type",
  "u1",
  "u2",
  "unicode",
  "values",
  "vector-effect",
  "viewbox",
  "visibility",
  "version",
  "vert-adv-y",
  "vert-origin-x",
  "vert-origin-y",
  "width",
  "word-spacing",
  "wrap",
  "writing-mode",
  "xchannelselector",
  "ychannelselector",
  "x",
  "x1",
  "x2",
  "xmlns",
  "y",
  "y1",
  "y2",
  "z",
  "zoomandpan"
]), gr = N([
  "accent",
  "accentunder",
  "align",
  "bevelled",
  "close",
  "columnalign",
  "columnlines",
  "columnspacing",
  "columnspan",
  "denomalign",
  "depth",
  "dir",
  "display",
  "displaystyle",
  "encoding",
  "fence",
  "frame",
  "height",
  "href",
  "id",
  "largeop",
  "length",
  "linethickness",
  "lquote",
  "lspace",
  "mathbackground",
  "mathcolor",
  "mathsize",
  "mathvariant",
  "maxsize",
  "minsize",
  "movablelimits",
  "notation",
  "numalign",
  "open",
  "rowalign",
  "rowlines",
  "rowspacing",
  "rowspan",
  "rspace",
  "rquote",
  "scriptlevel",
  "scriptminsize",
  "scriptsizemultiplier",
  "selection",
  "separator",
  "separators",
  "stretchy",
  "subscriptshift",
  "supscriptshift",
  "symmetric",
  "voffset",
  "width",
  "xmlns"
]), mt = N([
  "xlink:href",
  "xml:id",
  "xlink:title",
  "xml:space",
  "xmlns:xlink"
]), Ki = P(/{{[\w\W]*|^[\w\W]*}}/g), Qi = P(/<%[\w\W]*|^[\w\W]*%>/g), Ji = P(/\${[\w\W]*/g), br = P(/{{|}}|\${|<%|%>/), ea = P(/[^\t\n\f\r ]/), _r = P(/\u0000/g), ta = P(/^data-[\-\w.\u00B7-\uFFFF]+$/), na = P(/^aria-[\-\w]+$/), kr = P(/^(?:(?:(?:f|ht)tps?|mailto|tel|callto|sms|cid|xmpp|matrix):|[^a-z]|[a-z+.\-]+(?:[^a-z+.\-:]|$))/i), ra = P(/^(?:\w+script|data):/i), sa = P(/[\u0000-\u0020\u00A0\u1680\u180E\u2000-\u2029\u205F\u3000]/g), ia = P(/^html$/i), aa = P(/^[a-z][.\w]*(-[.\w]+)+$/i), tn = P(/<[/\w!]/g), oa = P(/<[/\w]/g), la = P(/<[/\w]|^-?>|--!?>|<!-$/g), ca = P(/<\/no(script|embed|frames)/i), wr = P(/\/>/i), ua = P(/((--!?|])>)|<\/(style|script|title|xmp|textarea|noscript|iframe|noembed|noframes)/i), ha = P(/^[\r\n\t ]+/), R = {
  element: 1,
  text: 3,
  processingInstruction: 7,
  comment: 8,
  document: 9,
  documentFragment: 11
}, pa = N(v({}, [
  "style",
  "script",
  "xmp",
  "iframe",
  "noembed",
  "noframes",
  "plaintext",
  "noscript"
])), fa = N(v({}, ["textarea", "title"])), da = N(v({}, [
  "area",
  "base",
  "basefont",
  "bgsound",
  "br",
  "col",
  "embed",
  "frame",
  "hr",
  "img",
  "input",
  "keygen",
  "link",
  "meta",
  "param",
  "source",
  "track",
  "wbr"
])), ma = function() {
  return typeof window > "u" ? null : window;
}, ga = function(e, t) {
  if (typeof e != "object" || typeof e.createPolicy != "function") return null;
  let n = null;
  const r = "data-tt-policy-suffix";
  t && t.hasAttribute(r) && (n = t.getAttribute(r));
  const a = "dompurify" + (n ? "#" + n : "");
  try {
    return e.createPolicy(a, {
      createHTML(c) {
        return c;
      },
      createScriptURL(c) {
        return c;
      }
    });
  } catch {
    return console.warn("TrustedTypes policy " + a + " could not be created."), null;
  }
}, yr = function() {
  return {
    afterSanitizeAttributes: [],
    afterSanitizeElements: [],
    afterSanitizeShadowDOM: [],
    beforeSanitizeAttributes: [],
    beforeSanitizeElements: [],
    beforeSanitizeShadowDOM: [],
    uponSanitizeAttribute: [],
    uponSanitizeElement: [],
    uponSanitizeShadowNode: []
  };
}, me = function(e, t, n, r) {
  return B(e, t) && Me(e[t]) ? v(r.base ? Ke(r.base) : {}, e[t], r.transform) : n;
}, nn = function(e, t, n) {
  const r = B(e, t) ? e[t] : void 0;
  return r && typeof r == "object" ? yt(r) : n;
};
function zr() {
  let s = arguments.length > 0 && arguments[0] !== void 0 ? arguments[0] : ma();
  const e = (g) => zr(g);
  if (e.version = "3.5.1", e.removed = [], !s || !s.document || s.document.nodeType !== R.document || !s.Element)
    return e.isSupported = !1, e;
  let t = s.document;
  const n = t, r = n.currentScript, a = s.HTMLTemplateElement, c = s.Node, h = s.Element, o = s.NodeFilter, m = s.DOMParser, d = s.MutationObserver, _ = s.trustedTypes, f = h.prototype, T = X(f, "remove"), x = X(f, "removeChild"), M = X(f, "removeAttributeNode"), G = X(f, "nextSibling"), z = X(f, "childNodes"), F = X(f, "parentNode"), Z = X(f, "shadowRoot"), Ie = X(f, "attributes"), ae = c && c.prototype ? X(c.prototype, "nodeType") : null, V = c && c.prototype ? X(c.prototype, "nodeName") : null, kn = c && c.prototype ? X(c.prototype, "ownerDocument") : null, q = function(i) {
    return ae ? ae(i) : i.nodeType;
  }, oe = function(i) {
    return V ? V(i) : i.nodeName;
  }, wn = Yi(f, "namespaceURI"), Je = function(i) {
    return wn ? wn(i) : i.namespaceURI;
  }, Fr = function(i) {
    return q(i) === R.element ? Ie(i) : null;
  };
  if (typeof a == "function") {
    const g = t.createElement("template");
    g.content && g.content.ownerDocument && (t = g.content.ownerDocument);
  }
  let Y, be = "", Et, yn = !1, $e = 0;
  const xn = function() {
    if ($e > 0) throw se('A configured TRUSTED_TYPES_POLICY callback (createHTML or createScriptURL) must not call DOMPurify.sanitize, as that causes infinite recursion. Do not pass a policy whose callbacks wrap DOMPurify as TRUSTED_TYPES_POLICY; see the "DOMPurify and Trusted Types" section of the README.');
  }, Ne = function(i) {
    xn(), $e++;
    try {
      return Y.createHTML(i);
    } finally {
      $e--;
    }
  }, Tn = function(i) {
    return Y && Ct ? Ne(i) : i;
  }, Wr = function(i) {
    xn(), $e++;
    try {
      return Y.createScriptURL(i);
    } finally {
      $e--;
    }
  }, Ur = function() {
    return yn || (Et = ga(_, r), yn = !0), Et;
  }, et = t, vt = et.implementation, Br = et.createNodeIterator, jr = et.createDocumentFragment, qr = et.getElementsByTagName, Hr = n.importNode;
  let I = yr();
  e.isSupported = typeof Dr == "function" && typeof F == "function" && vt && vt.createHTMLDocument !== void 0;
  const Gr = Ki, Yr = Qi, Vr = Ji, Xr = ta, Zr = na, Kr = ra, Qr = sa, Jr = aa;
  let En = kr, O = null;
  const St = v({}, [
    ...fr,
    ...Kt,
    ...Qt,
    ...Jt,
    ...dr
  ]);
  let C = null;
  const At = v({}, [
    ...mr,
    ...en,
    ...gr,
    ...mt
  ]);
  let ee = null, ze = null, vn = null;
  const pe = Object.seal(ge(null, {
    tagCheck: {
      writable: !0,
      configurable: !1,
      enumerable: !0,
      value: null
    },
    attributeCheck: {
      writable: !0,
      configurable: !1,
      enumerable: !0,
      value: null
    }
  }));
  let Sn = !0, Rt = !0, An = !1, Lt = !0, le = !1, _e = !0, ke = !1, tt = !1, nt = null, rt = null, Ot = !1, Se = !1, st = !1, Ct = !1, Rn = !0, Ln = !1;
  const On = "user-content-";
  let Pt = !0, Mt = !1, ce = null, we = null, Ae = !1, ye = null;
  const Cn = v({}, [
    "annotation-xml",
    "audio",
    "colgroup",
    "desc",
    "foreignobject",
    "head",
    "iframe",
    "math",
    "mi",
    "mn",
    "mo",
    "ms",
    "mtext",
    "noembed",
    "noframes",
    "noscript",
    "plaintext",
    "script",
    "selectedcontent",
    "style",
    "svg",
    "template",
    "thead",
    "title",
    "video",
    "xmp"
  ]);
  let Pn = null;
  const Mn = v({}, [
    "audio",
    "video",
    "img",
    "source",
    "image",
    "track"
  ]);
  let Dn = null;
  const In = v({}, [
    "alt",
    "class",
    "for",
    "id",
    "label",
    "name",
    "pattern",
    "placeholder",
    "role",
    "summary",
    "title",
    "value",
    "style",
    "xmlns"
  ]), it = "http://www.w3.org/1998/Math/MathML", at = "http://www.w3.org/2000/svg", K = "http://www.w3.org/1999/xhtml";
  let Re = K, Dt = !1, $n = null;
  const es = v({}, [
    it,
    at,
    K
  ], Xt), ts = N(v({}, [
    "mi",
    "mo",
    "mn",
    "ms",
    "mtext"
  ]));
  let It = null;
  const ns = N(v({}, ["annotation-xml"]));
  let $t = null;
  const rs = N(ge(null)), ss = v({}, [
    "title",
    "style",
    "font",
    "a",
    "script"
  ]);
  let Le = null;
  const is = ["application/xhtml+xml", "text/html"], as = "text/html";
  let D = null, Fe = null, ot = null;
  const os = t.createElement("form"), Nn = function(i) {
    return i instanceof RegExp || i instanceof Function;
  }, lt = function() {
    let i = arguments.length > 0 && arguments[0] !== void 0 ? arguments[0] : {};
    (!i || typeof i != "object") && (i = {}), i = yt(i), Le = is.indexOf(i.PARSER_MEDIA_TYPE) === -1 ? as : i.PARSER_MEDIA_TYPE, D = Le === "application/xhtml+xml" ? Xt : he, O = me(i, "ALLOWED_TAGS", St, { transform: D }), C = me(i, "ALLOWED_ATTR", At, { transform: D }), $n = me(i, "ALLOWED_NAMESPACES", es, { transform: Xt }), Dn = me(i, "ADD_URI_SAFE_ATTR", In, {
      transform: D,
      base: In
    }), Pn = me(i, "ADD_DATA_URI_TAGS", Mn, {
      transform: D,
      base: Mn
    }), ye = me(i, "FORBID_CONTENTS", Cn, { transform: D }), ze = me(i, "FORBID_TAGS", ge(null), { transform: D }), vn = me(i, "FORBID_ATTR", ge(null), { transform: D }), Ae = B(i, "USE_PROFILES") ? i.USE_PROFILES && typeof i.USE_PROFILES == "object" ? yt(i.USE_PROFILES) : i.USE_PROFILES : !1, Sn = i.ALLOW_ARIA_ATTR !== !1, Rt = i.ALLOW_DATA_ATTR !== !1, An = i.ALLOW_UNKNOWN_PROTOCOLS || !1, Lt = i.ALLOW_SELF_CLOSE_IN_ATTR !== !1, le = i.SAFE_FOR_TEMPLATES || !1, _e = i.SAFE_FOR_XML !== !1, ke = i.WHOLE_DOCUMENT || !1, Se = i.RETURN_DOM || !1, st = i.RETURN_DOM_FRAGMENT || !1, Ct = i.RETURN_TRUSTED_TYPE || !1, Ot = i.FORCE_BODY || !1, Rn = i.SANITIZE_DOM !== !1, Ln = i.SANITIZE_NAMED_PROPS || !1, Pt = i.KEEP_CONTENT !== !1, Mt = i.IN_PLACE || !1, En = Vi(i.ALLOWED_URI_REGEXP) ? i.ALLOWED_URI_REGEXP : kr, Re = typeof i.NAMESPACE == "string" ? i.NAMESPACE : K, It = nn(i, "MATHML_TEXT_INTEGRATION_POINTS", ts), $t = nn(i, "HTML_INTEGRATION_POINTS", ns);
    const l = nn(i, "CUSTOM_ELEMENT_HANDLING", rs);
    if (ee = ge(null), B(l, "tagNameCheck") && Nn(l.tagNameCheck) && (ee.tagNameCheck = l.tagNameCheck), B(l, "attributeNameCheck") && Nn(l.attributeNameCheck) && (ee.attributeNameCheck = l.attributeNameCheck), B(l, "allowCustomizedBuiltInElements") && typeof l.allowCustomizedBuiltInElements == "boolean" && (ee.allowCustomizedBuiltInElements = l.allowCustomizedBuiltInElements), P(ee), le && (Rt = !1), st && (Se = !0), Ae && ((B(i, "ALLOWED_TAGS") || B(i, "ALLOWED_ATTR")) && typeof console < "u" && typeof console.warn == "function" && console.warn("DOMPurify: USE_PROFILES overrides ALLOWED_TAGS and ALLOWED_ATTR. Do not use these options together."), O = v({}, dr), C = ge(null), Ae.html === !0 && (v(O, fr), v(C, mr)), Ae.svg === !0 && (v(O, Kt), v(C, en), v(C, mt)), Ae.svgFilters === !0 && (v(O, Qt), v(C, en), v(C, mt)), Ae.mathMl === !0 && (v(O, Jt), v(C, gr), v(C, mt))), pe.tagCheck = null, pe.attributeCheck = null, B(i, "ADD_TAGS") && (typeof i.ADD_TAGS == "function" ? pe.tagCheck = i.ADD_TAGS : Me(i.ADD_TAGS) && (O === St && (O = Ke(O)), v(O, i.ADD_TAGS, D))), B(i, "ADD_ATTR") && (typeof i.ADD_ATTR == "function" ? pe.attributeCheck = i.ADD_ATTR : Me(i.ADD_ATTR) && (C === At && (C = Ke(C)), v(C, i.ADD_ATTR, D))), B(i, "ADD_FORBID_CONTENTS") && Me(i.ADD_FORBID_CONTENTS) && (ye === Cn && (ye = Ke(ye)), v(ye, i.ADD_FORBID_CONTENTS, D)), Pt && (O["#text"] = !0), ke && v(O, [
      "html",
      "head",
      "body"
    ]), O.table && (O.tbody = !0, delete ze.tbody), i.TRUSTED_TYPES_POLICY) {
      if (typeof i.TRUSTED_TYPES_POLICY.createHTML != "function") throw se('TRUSTED_TYPES_POLICY configuration option must provide a "createHTML" hook.');
      if (typeof i.TRUSTED_TYPES_POLICY.createScriptURL != "function") throw se('TRUSTED_TYPES_POLICY configuration option must provide a "createScriptURL" hook.');
      const u = Y;
      Y = i.TRUSTED_TYPES_POLICY;
      try {
        be = Ne("");
      } catch (p) {
        throw Y = u, p;
      }
    } else i.TRUSTED_TYPES_POLICY === null ? (Y = void 0, be = "") : (Y === void 0 && (Y = Ur()), Y && typeof be == "string" && (be = Ne("")));
    Fe = N(i);
  }, zn = v({}, [
    ...Kt,
    ...Qt,
    ...Xi
  ]), Fn = v({}, [...Jt, ...Zi]), ls = function(i, l, u) {
    return l === K ? i === "svg" : l === it ? i === "svg" && (u === "annotation-xml" || It[u]) : !!zn[i];
  }, cs = function(i, l, u) {
    return l === K ? i === "math" : l === at ? i === "math" && $t[u] : !!Fn[i];
  }, us = function(i, l, u) {
    return l === at && !$t[u] || l === it && !It[u] ? !1 : !Fn[i] && (ss[i] || !zn[i]);
  }, hs = function(i) {
    const l = Je(i), u = he(oe(i)), p = F(i);
    let k = Re, w = "template";
    return p && q(p) === R.element && (k = Je(p), w = he(oe(p))), $n[l] ? l === at ? ls(u, k, w) : l === it ? cs(u, k, w) : l === K ? us(u, k, w) : Le === "application/xhtml+xml" : !1;
  }, fe = function(i) {
    Ge(e.removed, { element: i }), jn(i);
    try {
      F(i).removeChild(i);
    } catch {
      if (T(i), !F(i)) throw se("a node selected for removal could not be detached from its tree and cannot be safely returned; refusing to sanitize in place");
    }
  }, Wn = function(i, l, u) {
    try {
      M(i, l);
    } catch {
      try {
        i.removeAttribute(u);
      } catch {
      }
    }
  }, ps = function(i) {
    We(i);
    const l = z(i);
    l && H(lr(l), (u) => {
      try {
        x(i, u);
      } catch {
      }
    }), q(i) === R.element && Nt(i, !1);
  }, Oe = function(i, l, u) {
    if (!u) try {
      u = l.getAttributeNode(i);
    } catch {
      u = null;
    }
    if (Ge(e.removed, {
      attribute: u || null,
      from: l
    }), u) Wn(l, u, i);
    else try {
      l.removeAttribute(i);
    } catch {
    }
    if (i === "is")
      if (Se || st) try {
        fe(l);
      } catch {
      }
      else try {
        l.setAttribute(i, "");
      } catch {
      }
  }, Nt = function(i, l) {
    const u = Ie(i);
    if (u)
      for (let p = u.length - 1; p >= 0; --p) {
        const k = u[p], w = k && k.name;
        typeof w == "string" && !(l && C[D(w)]) && Wn(i, k, w);
      }
  }, zt = function(i, l) {
    let u = arguments.length > 2 && arguments[2] !== void 0 ? arguments[2] : !1;
    const p = [i];
    for (; p.length > 0; ) {
      const k = p.pop();
      if (l(k) === !1) continue;
      if (u && q(k) === R.element) {
        const y = Z(k);
        Ce(y) && p.push(y);
      }
      const w = z(k);
      if (w) for (let y = w.length - 1; y >= 0; --y) p.push(w[y]);
    }
  }, We = function(i) {
    zt(i, (l) => {
      q(l) === R.element && Nt(l, !0);
    });
  }, Ft = function(i) {
    const l = [];
    return zt(i, (u) => {
      l.push(u);
    }, !0), l;
  }, fs = function(i) {
    let l = null;
    return d && H(i, (u) => {
      q(u) === R.element && D(oe(u)) === "selectedcontent" && (l = l || new d(() => {
      }), l.observe(u, { childList: !0 }));
    }), l;
  }, ds = function(i) {
    H(i.takeRecords(), (l) => {
      H(l.addedNodes, We), H(l.removedNodes, We);
    }), i.disconnect();
  }, ms = function(i, l) {
    const u = Yt();
    H(Ft(i), (p) => {
      q(p) === R.element && Vt(u, p);
    }), H(l, (p) => {
      q(p) === R.element && !Ye(u, p) && Nt(p, !0);
    });
  }, Un = function(i, l) {
    let u = !1;
    return H(e.removed, (p) => {
      p.element && (u = u || p.element === i, We(p.element));
    }), ms(i, l), u;
  }, Wt = function(i, l) {
    ps(i), Un(i, l);
  }, Bn = 8, gs = function(i, l) {
    const u = ce;
    let p = null;
    const k = () => (p || (p = Yt(), H(l, (w) => {
      Vt(p, w);
    })), p);
    for (let w = 0; ; w++) {
      const y = Ft(i), A = [i];
      let ue = !1;
      if (H(y, (ne) => {
        q(ne) === R.documentFragment ? Ge(A, ne) : !ue && !Ye(u, ne) && (ue = Ye(k(), ne));
      }), !ue) return;
      if (w >= Bn) throw se("the tree kept changing during in-place sanitization; refusing to return it");
      H(A, (ne, re) => {
        bs(ne, re > 0, i, k());
      });
    }
  }, bs = function(i, l, u, p) {
    const k = ct(i);
    let w;
    for (; w = k.nextNode(); )
      !Ye(p, w) || Ye(ce, w) || (l && te(I.uponSanitizeShadowNode, w, null), jt(w, u));
  }, _s = function(i) {
    if (!ce) return;
    Vt(ce, i);
    const l = cr(we, i);
    if (l !== void 0) {
      if (l >= Bn) throw se("the tree kept changing during in-place sanitization; refusing to return it");
      ur(we, i, l + 1);
    }
  }, jn = function(i) {
    ce && (zi(ce, i), cr(we, i) === void 0 && ur(we, i, 0));
  }, qn = function(i, l) {
    return _e ? i === "patchsrc" ? !0 : i === "for" && l !== "label" && l !== "output" : !1;
  }, ks = function(i) {
    _e && zt(i, (l) => {
      const u = q(l);
      if (u === R.processingInstruction || u === R.comment && $(oa, l.data)) {
        try {
          T(l);
        } catch {
        }
        return !1;
      }
      if (u === R.element) {
        const p = l, k = D(oe(l));
        try {
          p.hasAttribute && p.hasAttribute("patchsrc") && p.removeAttribute("patchsrc"), p.hasAttribute && p.hasAttribute("for") && qn("for", k) && p.removeAttribute("for");
        } catch {
        }
      }
      return !0;
    });
  }, Hn = function(i) {
    let l = null, u = null;
    if (Ot) i = "<remove></remove>" + i;
    else {
      const w = Wi(i, ha);
      u = w && w[0];
    }
    Le === "application/xhtml+xml" && Re === K && (i = '<html xmlns="http://www.w3.org/1999/xhtml"><head></head><body>' + i + "</body></html>");
    const p = Y ? Ne(i) : i;
    if (Re === K) try {
      l = new m().parseFromString(p, Le);
    } catch {
    }
    if (!l || !l.documentElement) {
      l = vt.createDocument(Re, "template", null);
      try {
        l.documentElement.innerHTML = Dt ? be : p;
      } catch {
      }
    }
    const k = l.body || l.documentElement;
    return i && u && k.insertBefore(t.createTextNode(u), k.childNodes[0] || null), Re === K ? qr.call(l, ke ? "html" : "body")[0] : ke ? l.documentElement : k;
  }, ct = function(i) {
    let l = arguments.length > 1 && arguments[1] !== void 0 ? arguments[1] : !1;
    const u = kn ? kn(i) : i.ownerDocument;
    return Br.call(u || i, i, (l ? 0 : o.SHOW_ELEMENT) | o.SHOW_COMMENT | o.SHOW_TEXT | o.SHOW_PROCESSING_INSTRUCTION | o.SHOW_CDATA_SECTION, null);
  }, ut = function(i) {
    return i = Ve(i, Gr, " "), i = Ve(i, Yr, " "), i = Ve(i, Vr, " "), i;
  }, Ut = function(i) {
    var l;
    Bt(i);
    const u = (l = i.querySelectorAll) === null || l === void 0 ? void 0 : l.call(i, "template");
    u && H(u, (p) => {
      Ce(p.content) && Ut(p.content);
    });
  }, ws = "table,tbody,thead,tfoot,tr,colgroup", ys = v({}, [
    "caption",
    "colgroup",
    "col",
    "thead",
    "tbody",
    "tfoot",
    "tr",
    "td",
    "th",
    "style",
    "script",
    "template"
  ]), xs = function(i) {
    var l;
    if (Le === "application/xhtml+xml") return;
    const u = (l = i.querySelectorAll) === null || l === void 0 ? void 0 : l.call(i, ws);
    !u || u.length === 0 || H(u, (p) => {
      H(lr(z(p)), (k) => {
        const w = q(k);
        if (!(w === R.text ? $(ea, k.data) : w === R.element && !ys[he(oe(k))])) return;
        let y = p;
        for (; y && he(oe(y)) !== "table"; ) y = y === i ? null : F(y);
        const A = y && y !== i ? F(y) : null;
        if (A) try {
          A.insertBefore(k, y);
        } catch {
        }
      });
    });
  }, Bt = function(i) {
    xs(i), i.normalize();
    const l = ct(i, !0);
    let u = null, p = l.nextNode();
    for (; p; ) {
      let k = p.data;
      if ($(_r, k) && (k = Ve(k, _r, ""), p.data = k), $(br, k) && (k = ut(k), p.data = k), k && q(p) === R.text) {
        if (u) {
          const w = u.data, y = w[w.length - 1] + k[0];
          $(br, y) && (u.data = ut(w + k[0]));
        }
        u = p;
      }
      p = l.nextNode();
    }
  }, ht = function(i) {
    const l = V ? V(i) : null;
    return typeof l != "string" || D(l) !== "form" ? !1 : typeof i.nodeName != "string" || typeof i.textContent != "string" || typeof i.removeChild != "function" || i.attributes !== Ie(i) || typeof i.removeAttribute != "function" || typeof i.removeAttributeNode != "function" || typeof i.getAttributeNode != "function" || typeof i.setAttribute != "function" || typeof i.namespaceURI != "string" || typeof i.insertBefore != "function" || typeof i.hasChildNodes != "function" || i.nodeType !== ae(i) || i.childNodes !== z(i);
  }, Gn = function(i) {
    if (!ae || typeof i != "object" || i === null) return null;
    try {
      const l = ae(i);
      return typeof l == "number" ? l : null;
    } catch {
      return null;
    }
  }, Ce = function(i) {
    return Gn(i) === R.documentFragment;
  }, Ue = function(i) {
    return Gn(i) !== null;
  };
  function te(g, i, l) {
    g.length !== 0 && H(g, (u) => {
      u.call(e, i, l, Fe);
    });
  }
  const Ts = function(i, l) {
    const u = !!da[l], p = !!pa[l];
    return !u && !p && !fa[l] || Je(i) !== K ? !1 : u ? i.hasChildNodes() : Ue(i.firstElementChild) ? !0 : p && typeof i.textContent == "string" && $(tn, i.textContent);
  }, Es = function(i, l, u, p) {
    return !!(_e && u === R.element && !(l === "body" && F(i) === p) && i.hasChildNodes() && !Ue(i.firstElementChild) && $(tn, i.textContent) && $(tn, i.innerHTML) || _e && u === R.element && Ts(i, l) || u === R.processingInstruction || _e && u === R.comment && $(la, i.data));
  }, pt = function(i, l) {
    if (i instanceof RegExp) return $(i, l);
    if (i instanceof Function) {
      for (var u = arguments.length, p = new Array(u > 2 ? u - 2 : 0), k = 2; k < u; k++) p[k - 2] = arguments[k];
      return !!i(l, ...p);
    }
    return !1;
  }, vs = function(i, l, u) {
    if (!ze[l] && Xn(l) && pt(ee.tagNameCheck, l)) return !1;
    if (Pt && !ye[l] && !ye[he(l)]) {
      const p = F(i), k = z(i);
      if (k && p && i !== u) {
        const w = k.length;
        for (let y = w - 1; y >= 0; --y) p.insertBefore(k[y], G(i));
      }
    }
    return fe(i), !0;
  }, Yn = function(i, l, u, p) {
    return i.length === 0 ? l : l === u || l === p ? Ke(l) : l;
  }, Be = function(i, l) {
    return i === l || F(i) !== null ? !1 : (Mt && We(i), jn(i), !0);
  }, Ss = function(i, l) {
    if (_s(i), te(I.beforeSanitizeElements, i, null), Be(i, l)) return !0;
    if (ht(i))
      return fe(i), !0;
    const u = D(oe(i)), p = q(i);
    if (O = Yn(I.uponSanitizeElement, O, St, nt), te(I.uponSanitizeElement, i, {
      tagName: u,
      allowedTags: O
    }), Be(i, l)) return !0;
    if (Es(i, u, p, l))
      return fe(i), !0;
    if ((ze[u] || !(pe.tagCheck instanceof Function && pe.tagCheck(u)) && !O[u]) && vs(i, u, l)) return !0;
    if (p === R.element && !hs(i) || (u === "noscript" || u === "noembed" || u === "noframes") && $(ca, i.innerHTML))
      return fe(i), !0;
    if (le && p === R.text) {
      const k = i.textContent, w = ut(k);
      k !== w && (Ge(e.removed, { element: i.cloneNode() }), i.textContent = w);
    }
    return te(I.afterSanitizeElements, i, null), Be(i, l);
  }, Vn = function(i, l, u) {
    if (vn[l] || qn(l, i) || Rn && (l === "id" || l === "name") && (u in t || u in os)) return !1;
    const p = C[l] || pe.attributeCheck instanceof Function && pe.attributeCheck(l, i);
    if (Rt && $(Xr, l) || Sn && $(Zr, l)) return !0;
    if (!p) return Xn(i) && pt(ee.tagNameCheck, i) && pt(ee.attributeNameCheck, l, i) || l === "is" && ee.allowCustomizedBuiltInElements && pt(ee.tagNameCheck, u);
    if (Dn[l]) return !0;
    const k = Ve(u, Qr, "");
    return $(En, k) || (l === "src" || l === "xlink:href" || l === "href") && i !== "script" && Zt(u, "data:") === 0 && Pn[i] || An && !$(Kr, k) ? !0 : !u;
  }, As = v({}, [
    "annotation-xml",
    "color-profile",
    "font-face",
    "font-face-format",
    "font-face-name",
    "font-face-src",
    "font-face-uri",
    "missing-glyph"
  ]), Xn = function(i) {
    return !As[he(i)] && $(Jr, i);
  }, Rs = function(i, l, u, p) {
    if (Y && typeof _ == "object" && typeof _.getAttributeType == "function" && !u) switch (_.getAttributeType(i, l)) {
      case "TrustedHTML":
        return Ne(p);
      case "TrustedScriptURL":
        return Wr(p);
    }
    return p;
  }, Ls = function(i, l, u, p) {
    try {
      return u ? i.setAttributeNS(u, l, p) : i.setAttribute(l, p), ht(i) ? (fe(i), !1) : !0;
    } catch {
      return Oe(l, i), !1;
    }
  }, Zn = function(i, l) {
    return _e && $(ua, l) ? !0 : he(i) === "attributename" && Zt(l, "href") !== -1;
  }, Os = function(i, l) {
    if (te(I.beforeSanitizeAttributes, i, null), Be(i, l)) return;
    const u = Fr(i);
    if (!u || ht(i)) return;
    C = Yn(I.uponSanitizeAttribute, C, At, rt);
    const p = {
      attrName: "",
      attrValue: "",
      keepAttr: !0,
      allowedAttributes: C,
      forceKeepAttr: void 0
    };
    let k = u.length;
    const w = D(oe(i));
    for (; k--; ) {
      const y = u[k];
      if (!y) continue;
      const A = y.name, ue = y.namespaceURI, ne = y.value, re = D(A), xe = ne;
      let W = A === "value" ? xe : Ui(xe), U = !1;
      if (p.attrName = re, p.attrValue = W, p.keepAttr = !0, p.forceKeepAttr = void 0, te(I.uponSanitizeAttribute, i, p), W = p.attrValue, Ln && (re === "id" || re === "name") && Zt(W, On) !== 0 && (Oe(A, i, y), W = On + W, U = !0), Zn(A, W)) {
        Oe(A, i, y);
        continue;
      }
      if (!p.forceKeepAttr) {
        if (!p.keepAttr) {
          Oe(A, i, y);
          continue;
        }
        if (!Lt && $(wr, W)) {
          Oe(A, i, y);
          continue;
        }
        if (le && (W = ut(W)), !Vn(w, re, W)) {
          Oe(A, i, y);
          continue;
        }
        W = Rs(w, re, ue, W), W !== xe && Ls(i, A, ue, W) && U && or(e.removed);
      }
    }
    te(I.afterSanitizeAttributes, i, null), Be(i, l);
  }, jt = function(i, l) {
    Ss(i, l), Os(i, l), Ce(i.content) && qt(i.content);
  }, qt = function(i) {
    let l = null;
    const u = ct(i);
    for (te(I.beforeSanitizeShadowDOM, i, null); l = u.nextNode(); )
      if (te(I.uponSanitizeShadowNode, l, null), jt(l, i), q(l) === R.element) {
        const p = Z(l);
        Ce(p) && (Ht(p), qt(p));
      }
    le && Bt(i), te(I.afterSanitizeShadowDOM, i, null);
  }, Ht = function(i) {
    const l = [{
      node: i,
      shadow: null
    }];
    for (; l.length > 0; ) {
      const u = l.pop();
      if (u.shadow) {
        qt(u.shadow);
        continue;
      }
      const p = u.node, k = q(p) === R.element, w = z(p);
      if (w) for (let y = w.length - 1; y >= 0; --y) l.push({
        node: w[y],
        shadow: null
      });
      if (k) {
        const y = V ? V(p) : null;
        if (typeof y == "string" && D(y) === "template") {
          const A = p.content;
          Ce(A) && l.push({
            node: A,
            shadow: null
          });
        }
      }
      if (k) {
        const y = Z(p);
        Ce(y) && l.push({
          node: null,
          shadow: y
        }, {
          node: y,
          shadow: null
        });
      }
    }
  }, Cs = function(i) {
    let l = arguments.length > 1 && arguments[1] !== void 0 ? arguments[1] : {}, u = null, p = null, k = null, w = null;
    if (Dt = !i, Dt && (i = "<!-->"), typeof i != "string" && !Ue(i) && (i = Gi(i), typeof i != "string"))
      throw se("dirty is not a string, aborting");
    if (!e.isSupported) return i;
    tt ? (O = nt, C = rt) : lt(l), ot = Fe, e.removed = [];
    const y = Mt && typeof i != "string" && Ue(i);
    let A = [];
    const ue = ce, ne = we;
    if (y) {
      ks(i), A = Ft(i);
      const U = oe(i);
      if (typeof U == "string") {
        const je = D(U);
        if (!O[je] || ze[je])
          throw Wt(i, A), se("root node is forbidden and cannot be sanitized in-place");
      }
      if (ht(i))
        throw Wt(i, A), se("root node is clobbered and cannot be sanitized in-place");
      ce = Yt(), we = Fi();
    } else if (Ue(i)) {
      u = Hn("<!---->");
      const U = u.ownerDocument;
      p = U.importNode(i, !0);
      const je = p.nodeType === R.element && Je(p) === K;
      je && U.body && p.nodeName === "BODY" ? (U.documentElement.replaceChild(p, U.body), u = p) : je && p.nodeName === "HTML" ? (U.replaceChild(p, U.documentElement), u = p) : u.appendChild(p), Ht(u);
    } else {
      if (!Se && !le && !ke && i.indexOf("<") === -1) return Tn(i);
      if (u = Hn(i), !u) return Se ? null : Ct ? be : "";
    }
    u && Ot && fe(u.firstChild);
    const re = y ? i : u;
    let xe = null;
    try {
      y && (xe = fs(A), Ht(i));
      const U = ct(re);
      for (; k = U.nextNode(); ) jt(k, re);
      y && gs(i, A);
    } catch (U) {
      throw y && Wt(i, A), U;
    } finally {
      xe && ds(xe), ce = ue, we = ne;
    }
    if (y) {
      if (Un(i, A)) throw se("a node selected for removal could not be safely returned; refusing to sanitize in place");
      return le && Ut(i), i;
    }
    if (Se) {
      if (le && Ut(u), st)
        for (w = jr.call(u.ownerDocument); u.firstChild; ) w.appendChild(u.firstChild);
      else w = u;
      return (C.shadowroot || C.shadowrootmode) && (w = Hr.call(n, w, !0)), w;
    }
    le && Bt(u);
    let W = ke ? u.outerHTML : u.innerHTML;
    return ke && O["!doctype"] && u.ownerDocument && u.ownerDocument.doctype && u.ownerDocument.doctype.name && $(ia, u.ownerDocument.doctype.name) && (W = "<!DOCTYPE " + u.ownerDocument.doctype.name + `>
` + W), Tn(W);
  };
  return e.sanitize = function(g) {
    let i = arguments.length > 1 && arguments[1] !== void 0 ? arguments[1] : {};
    const l = ot, u = O, p = C, k = e.removed;
    ot = null;
    try {
      return Cs(g, i);
    } finally {
      ot = l, l && (tt || lt(l), O = u, C = p, e.removed = k);
    }
  }, e.setConfig = function() {
    let g = arguments.length > 0 && arguments[0] !== void 0 ? arguments[0] : {};
    lt(g), tt = !0, nt = O, rt = C;
  }, e.clearConfig = function() {
    Fe = null, tt = !1, nt = null, rt = null, Y = Et, be = "";
  }, e.isValidAttribute = function(g, i, l) {
    Fe || lt({});
    const u = D(g), p = D(i);
    return typeof l == "string" && (Zn(i, l) || !Lt && $(wr, l)) ? !1 : Vn(u, p, l);
  }, e.addHook = function(g, i) {
    typeof i == "function" && B(I, g) && Ge(I[g], i);
  }, e.removeHook = function(g, i) {
    if (B(I, g)) {
      if (i !== void 0) {
        const l = $i(I[g], i);
        return l === -1 ? void 0 : Ni(I[g], l, 1)[0];
      }
      return or(I[g]);
    }
  }, e.removeHooks = function(g) {
    B(I, g) && (I[g] = []);
  }, e.removeAllHooks = function() {
    I = yr();
  }, e;
}
var ba = zr();
class xr {
  constructor(e, t) {
    b(this, "container");
    b(this, "viewer");
    b(this, "output");
    b(this, "input");
    b(this, "history", []);
    b(this, "historyIdx", -1);
    this.container = e, this.viewer = t, e.innerHTML = `
      <div class="repl-header">Command Line</div>
      <div class="repl-output"></div>
      <div class="repl-input-row">
        <span class="repl-prompt">Patinae&gt;</span>
        <input class="repl-input" type="text" placeholder="Type a command..." spellcheck="false" autocomplete="off" />
      </div>
    `, this.output = e.querySelector(".repl-output"), this.input = e.querySelector(".repl-input"), this.input.addEventListener("keydown", (n) => this.onKey(n));
  }
  async onKey(e) {
    if (e.key === "Enter") {
      const t = this.input.value.trim();
      if (!t) return;
      this.history.push(t), this.historyIdx = this.history.length, this.input.value = "", this.appendLine(`Patinae> ${t}`, "cmd");
      const n = await this.viewer.execute(t);
      for (const r of n.messages)
        this.appendOutputMessage({ level: r.kind.toLowerCase(), text: r.text, format: r.format });
      if ("Err" in n.result) {
        const r = n.result.Err;
        n.messages.some((a) => a.kind === "Error" && a.text === r) || this.appendLine(r, "error");
      }
    } else e.key === "ArrowUp" ? (e.preventDefault(), this.historyIdx > 0 && (this.historyIdx--, this.input.value = this.history[this.historyIdx])) : e.key === "ArrowDown" && (e.preventDefault(), this.historyIdx < this.history.length - 1 ? (this.historyIdx++, this.input.value = this.history[this.historyIdx]) : (this.historyIdx = this.history.length, this.input.value = ""));
  }
  appendOutputMessage(e) {
    if (e.level === "clear") {
      this.clearOutput();
      return;
    }
    this.appendLine(e.text, e.level, e.format);
  }
  appendLine(e, t, n = "text") {
    const r = document.createElement("div");
    if (r.className = `repl-line repl-${t}`, n === "markdown") {
      r.classList.add("repl-markdown"), r.innerHTML = ba.sanitize(S.parse(e, { async: !1 }), {
        USE_PROFILES: { html: !0 },
        FORBID_TAGS: ["img", "video", "audio", "iframe", "style"],
        FORBID_ATTR: ["style"]
      });
      for (const a of r.querySelectorAll("a"))
        a.target = "_blank", a.rel = "noopener noreferrer";
    } else
      r.textContent = e;
    this.output.appendChild(r), this.output.scrollTop = this.output.scrollHeight;
  }
  clearOutput() {
    this.output.replaceChildren();
  }
  update() {
  }
  destroy() {
    this.container.innerHTML = "";
  }
}
const _a = ["lines", "sticks", "cartoon", "spheres", "surface"];
class ka {
  constructor(e, t) {
    b(this, "container");
    b(this, "viewer");
    b(this, "list");
    b(this, "selectedObject", null);
    this.container = e, this.viewer = t, e.innerHTML = `
      <div class="panel-header">Objects</div>
      <div class="object-list"></div>
    `, this.list = e.querySelector(".object-list");
  }
  update() {
    const e = this.viewer.getObjectInfos();
    this.list.innerHTML = "";
    for (const n of e) {
      const r = n.name, a = document.createElement("div");
      a.className = `object-row${n.parent_group ? " grouped" : ""}${this.selectedObject === r ? " selected" : ""}`, a.dataset.objectName = r, a.setAttribute("role", "button"), a.setAttribute("aria-selected", String(this.selectedObject === r)), n.focus_disabled_reason && a.setAttribute("aria-description", n.focus_disabled_reason), a.tabIndex = 0, a.addEventListener("click", (_) => {
        _.target.closest("button, select") || this.selectObject(r);
      }), a.addEventListener("keydown", (_) => {
        (_.key === "Enter" || _.key === " ") && (_.preventDefault(), this.selectObject(r));
      }), a.addEventListener("dblclick", () => {
        n.can_focus && this.viewer.execute(`zoom ${r}`);
      });
      const c = document.createElement("button");
      c.className = `obj-vis ${n.enabled ? "enabled" : "disabled"}`, c.textContent = n.enabled ? "V" : "-", c.title = n.enabled ? "Hide" : "Show", c.addEventListener("click", () => {
        this.viewer.execute(n.enabled ? `disable ${r}` : `enable ${r}`);
      });
      const h = document.createElement("span");
      h.className = `obj-kind obj-kind-${ya(n)}`, n.multicolor && h.classList.add("multicolor"), h.textContent = xa(n), h.title = rn(n), h.setAttribute("aria-label", rn(n)), h.style.color = Ta(n.color);
      const o = document.createElement("span");
      o.className = "obj-name", o.textContent = r, o.title = [
        `${r} — ${rn(n)}`,
        n.parent_group ? `Group: ${n.parent_group}` : null,
        n.focus_disabled_reason
      ].filter(Boolean).join(" · ");
      const m = document.createElement("span");
      if (m.className = "obj-metadata", n.object_type === "molecule" ? (m.textContent = n.storage_mode === "instanced" ? `${n.displayed_atom_count} (${n.instance_count} copies)` : `${n.atom_count}`, m.title = n.storage_mode === "instanced" ? `${n.atom_count} stored atoms · ${n.displayed_atom_count} displayed atoms · shared colors and representations` : `${n.atom_count} atoms`) : n.object_type === "measurement" ? (m.textContent = `${n.entity_count}`, m.title = `${n.entity_count} measurement ${Tr(n.entity_count, "entity", "entities")}`) : n.object_type === "label" ? (m.textContent = `${n.entity_count}`, m.title = `${n.entity_count} ${Tr(n.entity_count, "label", "labels")}`) : m.textContent = "map", a.appendChild(c), a.appendChild(h), a.appendChild(o), a.appendChild(m), n.has_unresolved_entities) {
        const _ = document.createElement("span");
        _.className = "obj-warning", _.textContent = "!", _.title = "One or more annotation entities are unresolved", _.setAttribute("aria-label", _.title), a.appendChild(_);
      }
      if (n.has_representations) {
        const _ = document.createElement("span");
        _.className = "obj-reps";
        for (const f of _a) {
          const T = document.createElement("button");
          T.className = "rep-btn", T.textContent = f.charAt(0).toUpperCase(), T.title = f, T.addEventListener("click", () => {
            this.viewer.execute(`show ${f}, ${r}`);
          }), _.appendChild(T);
        }
        a.appendChild(_);
      }
      const d = wa(n, (_) => {
        this.runObjectAction(n, _);
      });
      d && a.appendChild(d), this.list.appendChild(a);
    }
    const t = this.viewer.getSelectionList();
    if (t.length > 0) {
      const n = document.createElement("hr");
      n.className = "object-list-separator", this.list.appendChild(n);
      for (const r of t) {
        const a = document.createElement("div");
        a.className = "object-row selection-row";
        const c = document.createElement("button");
        c.className = `obj-vis selection-vis ${r.visible ? "enabled" : "disabled"}`, c.textContent = r.visible ? "V" : "-", c.title = r.visible ? "Hide indicators" : "Show indicators", c.addEventListener("click", () => {
          this.viewer.execute(`toggle ${r.name}`);
        });
        const h = document.createElement("span");
        h.className = "obj-name selection-name", h.textContent = `(${r.name})`, h.title = r.expression;
        const o = document.createElement("button");
        o.className = "rep-btn selection-delete", o.textContent = "X", o.title = "Delete selection", o.addEventListener("click", () => {
          this.viewer.execute(`deselect ${r.name}`);
        }), a.appendChild(c), a.appendChild(h), a.appendChild(o), this.list.appendChild(a);
      }
    }
  }
  destroy() {
    this.container.innerHTML = "";
  }
  selectObject(e) {
    this.selectedObject = e;
    for (const t of this.list.querySelectorAll(".object-row[data-object-name]")) {
      const n = t.dataset.objectName === e;
      t.classList.toggle("selected", n), t.setAttribute("aria-selected", String(n));
    }
  }
  runObjectAction(e, t) {
    var n, r, a;
    switch (t) {
      case "focus":
        this.viewer.execute(`zoom ${e.name}`);
        break;
      case "color": {
        const c = (n = window.prompt(`Color for ${e.name}:`, "cyan")) == null ? void 0 : n.trim();
        c && this.viewer.execute(`color ${c}, ${e.name}`);
        break;
      }
      case "rename": {
        const c = (r = window.prompt(`Rename ${e.name}:`, e.name)) == null ? void 0 : r.trim();
        c && c !== e.name && (this.viewer.execute(`set_name ${e.name}, ${c}`), this.selectedObject === e.name && (this.selectedObject = c));
        break;
      }
      case "group": {
        const c = (a = window.prompt(`Add ${e.name} to group:`)) == null ? void 0 : a.trim();
        c && this.viewer.execute(`group ${c}, ${e.name}, action=add`);
        break;
      }
      case "delete":
        window.confirm(`Delete ${e.name}?`) && (this.viewer.execute(`delete ${e.name}`), this.selectedObject === e.name && (this.selectedObject = null));
        break;
    }
  }
}
function wa(s, e) {
  const t = [];
  if (s.can_focus ? t.push(["focus", "Focus", !1]) : s.focus_disabled_reason && t.push(["focus", `Focus — ${s.focus_disabled_reason}`, !0]), s.can_color && t.push(["color", "Color…", !1]), s.can_rename && t.push(["rename", "Rename…", !1]), s.can_group && t.push(["group", "Add to group…", !1]), s.can_delete && t.push(["delete", "Delete…", !1]), t.length === 0) return null;
  const n = document.createElement("select");
  n.className = "obj-actions", n.title = `Actions for ${s.name}`, s.focus_disabled_reason && (n.title += ` · ${s.focus_disabled_reason}`), n.setAttribute("aria-label", n.title);
  const r = document.createElement("option");
  r.value = "", r.textContent = "•••", n.appendChild(r);
  for (const [a, c, h] of t) {
    const o = document.createElement("option");
    o.value = a, o.textContent = c, o.disabled = h, n.appendChild(o);
  }
  return n.addEventListener("change", () => {
    const a = n.value;
    n.value = "", a && e(a);
  }), n;
}
function ya(s) {
  return s.object_type === "measurement" ? s.measurement_kind ?? "measurement" : s.object_type;
}
function rn(s) {
  switch (s.object_type) {
    case "molecule":
      return "Molecule";
    case "map":
      return "Map";
    case "measurement":
      switch (s.measurement_kind) {
        case "distance":
          return "Distance measurement";
        case "angle":
          return "Angle measurement";
        case "dihedral":
          return "Dihedral measurement";
        default:
          return "Measurement";
      }
    case "label":
      return "Label collection";
  }
}
function xa(s) {
  switch (s.object_type) {
    case "molecule":
      return "M";
    case "map":
      return "▦";
    case "measurement":
      switch (s.measurement_kind) {
        case "distance":
          return "↔";
        case "angle":
          return "∠";
        case "dihedral":
          return "⟳";
        default:
          return "⟷";
      }
    case "label":
      return "T";
  }
}
function Ta(s) {
  const e = s.map((t) => Math.round(Math.min(1, Math.max(0, t)) * 255));
  return `rgb(${e[0]}, ${e[1]}, ${e[2]})`;
}
function Tr(s, e, t) {
  return s === 1 ? e : t;
}
class Ea {
  constructor(e, t) {
    b(this, "container");
    b(this, "viewer");
    b(this, "content");
    this.container = e, this.viewer = t, e.innerHTML = `
      <div class="panel-header">Sequence</div>
      <div class="sequence-content"></div>
    `, this.content = e.querySelector(".sequence-content");
  }
  update() {
    const e = this.viewer.getSequenceData();
    this.content.innerHTML = "";
    for (const t of e) {
      const n = document.createElement("div");
      n.className = "seq-chain";
      const r = document.createElement("div");
      r.className = "seq-chain-header", r.textContent = `${t.object_name} / ${t.chain_id || "?"}`, n.appendChild(r);
      const a = document.createElement("div");
      a.className = "seq-residues";
      for (const c of t.residues) {
        const h = document.createElement("span");
        if (h.className = "seq-residue", h.textContent = c.one_letter, h.title = `${c.resn} ${c.resv}`, h.addEventListener("click", () => {
          const o = `${t.object_name} and chain ${t.chain_id} and resi ${c.resv}`;
          this.viewer.execute(`select sele, ${o}`);
        }), a.appendChild(h), c.resv % 10 === 0) {
          const o = document.createElement("span");
          o.className = "seq-spacer", o.textContent = " ", a.appendChild(o);
        }
      }
      n.appendChild(a), this.content.appendChild(n);
    }
  }
  destroy() {
    this.container.innerHTML = "";
  }
}
class va {
  constructor(e, t) {
    b(this, "container");
    b(this, "viewer");
    b(this, "frameLabel", null);
    b(this, "slider", null);
    b(this, "playBtn", null);
    this.container = e, this.viewer = t, e.innerHTML = `
      <div class="panel-header">Movie</div>
      <div class="movie-controls">
        <div class="movie-buttons">
          <button class="movie-btn" data-action="beginning" title="Beginning">|&lt;</button>
          <button class="movie-btn" data-action="backward" title="Step back">&lt;</button>
          <button class="movie-btn movie-play" data-action="play" title="Play/Pause">&#9654;</button>
          <button class="movie-btn" data-action="forward" title="Step forward">&gt;</button>
          <button class="movie-btn" data-action="end" title="End">&gt;|</button>
        </div>
        <div class="movie-timeline">
          <input type="range" class="movie-slider" min="1" max="1" value="1" />
          <span class="movie-frame-label">1 / 1</span>
        </div>
      </div>
    `, this.frameLabel = e.querySelector(".movie-frame-label"), this.slider = e.querySelector(".movie-slider"), this.playBtn = e.querySelector(".movie-play"), e.querySelectorAll(".movie-btn").forEach((n) => {
      n.addEventListener("click", () => {
        switch (n.dataset.action) {
          case "play":
            this.viewer.execute("mplay");
            break;
          case "beginning":
            this.viewer.execute("frame 1");
            break;
          case "end": {
            const a = this.viewer.getMovieState();
            this.viewer.execute(`frame ${a.frame_count}`);
            break;
          }
          case "forward":
            this.viewer.execute("forward");
            break;
          case "backward":
            this.viewer.execute("backward");
            break;
        }
      });
    }), this.slider.addEventListener("input", () => {
      const n = parseInt(this.slider.value, 10);
      this.viewer.execute(`frame ${n}`);
    });
  }
  update() {
    const e = this.viewer.getMovieState();
    this.slider && (this.slider.max = String(Math.max(1, e.frame_count)), this.slider.value = String(e.current_frame + 1)), this.frameLabel && (this.frameLabel.textContent = `${e.current_frame + 1} / ${Math.max(1, e.frame_count)}`), this.playBtn && (this.playBtn.textContent = e.is_playing ? "⏸" : "▶");
  }
  destroy() {
    this.container.innerHTML = "";
  }
}
class Sa {
  constructor(e, t = {}) {
    b(this, "core");
    b(this, "events", new Ws());
    b(this, "panels", /* @__PURE__ */ new Map());
    b(this, "options");
    /** This facade reads the viewer's Rust registry; it stores no task state. */
    b(this, "tasks", {
      get: async (e) => this.core.requestWasm("get_task", (t) => t.get_task(e)),
      list: async (e = {}) => this.core.requestWasm("list_tasks", (t) => t.list_tasks(e)),
      cancel: async (e) => this.core.requestWasm("cancel_task", (t) => t.cancel_task(e)),
      wait: async (e, t) => await this.core.requestWasm("wait_task", (n) => n.wait_task(e, t))
    });
    this.options = t, this.core = new Fs(e), t.defer && this.core.setDeferred(!0, t.revealDuration ?? 150);
  }
  async init() {
    const e = await this.core.init({
      picking: this.options.picking ?? !1,
      selectionOverlay: this.options.selectionOverlay,
      memoryProfile: this.options.memoryProfile
    });
    this.options.picking && this.core.requireWasm("set_picking_enabled", (n) => n.set_picking_enabled(!0)), this.core.onOutput = (n) => this.emitRendererOutput(n), e.set_task_listener((n) => {
      for (const r of n) this.events.emit("tasks.changed", r);
      this.refreshPanels();
    }), this.core.onPick = (n) => {
      const r = n ?? {
        object_name: null,
        atom_index: null,
        chain: null,
        residue: null,
        expression: null
      };
      this.events.emit("atom-picked", r), this.refreshPanels();
    };
    const t = [];
    if (this.options.layout)
      t.push(...this.options.layout);
    else if (this.options.panels)
      for (const n of this.options.panels)
        t.push({ name: n, slot: "right" });
    for (const n of t) {
      let r;
      if (this.options.slots && (r = this.options.slots[n.slot]), r || (r = document.getElementById("sidebar")), !r) continue;
      const a = document.createElement("div");
      a.className = `patinae-panel patinae-panel-${n.name}`, n.collapsed && a.classList.add("collapsed"), r.appendChild(a);
      let c;
      switch (n.name) {
        case "repl":
          c = new xr(a, this);
          break;
        case "objects":
          c = new ka(a, this);
          break;
        case "sequence":
          c = new Ea(a, this);
          break;
        case "movie":
          c = new va(a, this);
          break;
      }
      this.panels.set(n.name, c);
    }
    this.events.emit("ready", {});
  }
  // ---------------------------------------------------------------------------
  // Deferred display
  // ---------------------------------------------------------------------------
  get isDeferred() {
    return this.core.isDeferred;
  }
  async show() {
    await this.core.reveal();
  }
  // ---------------------------------------------------------------------------
  // Picking
  // ---------------------------------------------------------------------------
  /**
   * Enable or disable cursor-based atom picking at runtime.
   *
   * When enabled, left-click picks atoms, updates the `sele` selection, and
   * fires `atom-picked` events. Can also be set at construction time via
   * `ViewerOptions.picking`.
   */
  setPicking(e) {
    this.core.callWasm("set_picking_enabled", (t) => t.set_picking_enabled(e));
  }
  /** Enable or disable the visible selection / hover overlay at runtime. */
  setSelectionOverlay(e) {
    this.core.callWasm(
      "set_selection_overlay_enabled",
      (t) => t.set_selection_overlay_enabled(e)
    );
  }
  // ---------------------------------------------------------------------------
  // Commands
  // ---------------------------------------------------------------------------
  /** Execute once and retain IDs of accepted work, including on partial failure. */
  async execute(e) {
    const t = this.core.requireWasm("execute", (n) => n.execute(e));
    return this.emitCommandMessages(t.messages.map((n) => ({
      level: n.kind.toLowerCase(),
      text: n.text,
      format: n.format
    }))), this.refreshPanels(), t;
  }
  /** Byte parsing is synchronous and therefore does not create a task. */
  loadData(e, t, n) {
    const r = this.core.requireWasm("load_data", (a) => a.load_data(e, t, n));
    return this.refreshPanels(), r;
  }
  /** Serialize a session, structure, or command log using the filename extension. */
  async exportFile(e, t = {}) {
    const n = t.state ?? -1;
    if (!Number.isInteger(n) || n < -2147483648 || n > 2147483647)
      throw new RangeError("state must be a 32-bit integer");
    return this.core.requestWasm(
      "export_file",
      (r) => r.export_file(e, t.selection ?? "all", n)
    );
  }
  /** Render a PNG at the requested pixel dimensions, including scene labels. */
  async exportPng(e = {}) {
    const { width: t, height: n, transparent: r } = e;
    for (const [a, c] of Object.entries({ width: t, height: n }))
      if (c !== void 0 && typeof c != "number")
        throw new TypeError(`PNG ${a} must be a number`);
    if (r !== void 0 && typeof r != "boolean")
      throw new TypeError("PNG transparent must be a boolean");
    return this.core.requestWasm("export_png", (a) => a.export_png(t, n, r));
  }
  /** URL loading uses the common parser and returns accepted task identities. */
  async loadUrl(e, t) {
    let n = `load ${JSON.stringify(new URL(e, location.href).href)}`;
    return t != null && t.name && (n += `, object=${JSON.stringify(t.name)}`), t != null && t.format && (n += `, format=${JSON.stringify(t.format)}`), this.execute(n);
  }
  // ---------------------------------------------------------------------------
  // Queries
  // ---------------------------------------------------------------------------
  getObjectNames() {
    return this.core.queryWasm(
      "get_object_names",
      [],
      (e) => e.get_object_names()
    );
  }
  getObjectInfo(e) {
    return this.core.queryWasm(
      "get_object_info",
      null,
      (t) => t.get_object_info(e)
    );
  }
  getObjectInfos() {
    return this.core.queryWasm(
      "get_object_infos",
      [],
      (e) => e.get_object_infos()
    );
  }
  getSequenceData() {
    return this.core.queryWasm(
      "get_sequence_data",
      [],
      (e) => e.get_sequence_data()
    );
  }
  getMovieState() {
    return this.core.queryWasm(
      "get_movie_state",
      { frame_count: 0, current_frame: 0, is_playing: !1, rock_enabled: !1 },
      (e) => e.get_movie_state()
    );
  }
  getSelectionList() {
    return this.core.queryWasm(
      "get_selection_list",
      [],
      (e) => e.get_selection_list()
    );
  }
  getPerformanceSnapshot() {
    return this.core.getPerformanceSnapshot();
  }
  resetPerformanceStats() {
    this.core.resetPerformanceStats();
  }
  countAtoms(e = "all") {
    return this.core.requireWasm("count_atoms", (t) => t.count_atoms(e));
  }
  // ---------------------------------------------------------------------------
  // Events
  // ---------------------------------------------------------------------------
  on(e, t) {
    this.events.on(e, t);
  }
  off(e, t) {
    this.events.off(e, t);
  }
  // ---------------------------------------------------------------------------
  // Panel management
  // ---------------------------------------------------------------------------
  refreshPanels() {
    for (const e of this.panels.values())
      e.update();
    this.events.emit("objects-changed", { names: this.getObjectNames() });
  }
  emitCommandMessages(e) {
    for (const t of e)
      this.events.emit("command-output", t);
  }
  emitRendererOutput(e) {
    this.events.emit("command-output", e);
    const t = this.panels.get("repl");
    t instanceof xr && t.appendOutputMessage(e);
  }
  destroy() {
    for (const e of this.panels.values())
      e.destroy();
    this.panels.clear(), this.core.destroy();
  }
}
function Ra(s = "patinae-viewer") {
  customElements.get(s) || customElements.define(
    s,
    class extends HTMLElement {
      constructor() {
        super(...arguments);
        b(this, "viewer", null);
      }
      async connectedCallback() {
        var x;
        const t = this.attachShadow({ mode: "open" }), n = document.createElement("div");
        n.style.width = "100%", n.style.height = "100%", n.style.position = "relative", t.appendChild(n);
        const r = this.getAttribute("panels"), a = r ? r.split(",").map((M) => M.trim()) : [], c = this.getAttribute("src"), h = this.getAttribute("command"), o = this.getAttribute("defer"), m = o !== null ? o !== "false" : !!(c || h), d = this.getAttribute("selection-overlay"), _ = d === null ? void 0 : d !== "false", f = (x = this.getAttribute("memory-profile")) == null ? void 0 : x.trim(), T = f === "performance" || f === "balanced" || f === "lite" || /^manual:[1-9]\d*$/.test(f ?? "") || f === "auto" ? f : void 0;
        if (this.viewer = new Sa(n, {
          panels: a,
          defer: m,
          selectionOverlay: _,
          memoryProfile: T
        }), await this.viewer.init(), c) {
          const M = c.split(/\s+/).filter(Boolean);
          for (const G of M) {
            const z = await this.viewer.loadUrl(G);
            if (await Promise.all(z.task_ids.map(async (F) => {
              const Z = await this.viewer.tasks.wait(F);
              if (Z.state !== "succeeded") throw new Error(`Task ${F} ${Z.state}`);
            })), "Err" in z.result) throw new Error(z.result.Err);
          }
        }
        if (h)
          for (const M of h.split(";")) {
            const G = M.trim();
            if (G) {
              const z = await this.viewer.execute(G);
              if (await Promise.all(z.task_ids.map(async (F) => {
                const Z = await this.viewer.tasks.wait(F);
                if (Z.state !== "succeeded") throw new Error(`Task ${F} ${Z.state}`);
              })), "Err" in z.result) throw new Error(z.result.Err);
            }
          }
        m && await this.viewer.show();
      }
      disconnectedCallback() {
        var t;
        (t = this.viewer) == null || t.destroy(), this.viewer = null;
      }
    }
  );
}
export {
  Sa as PatinaeViewer,
  Ra as registerElement
};
