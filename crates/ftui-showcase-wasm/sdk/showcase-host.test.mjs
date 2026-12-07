import assert from "node:assert/strict";
import test from "node:test";
import {
  MODIFIERS,
  STYLE_FLAGS,
  applyPatchesToGrid,
  computeGeometry,
  createGridState,
  decodeFlatPatches,
  encodeKeyEvent,
  encodeModifiers,
  encodeMouseEvent,
  mountShowcase,
} from "./showcase-host.js";

function logCase(name, status, detail = {}) {
  console.log(
    JSON.stringify({
      suite: "showcase-host",
      case: name,
      status,
      detail,
    }),
  );
}

function createFakeDom({
  clientWidth = 800,
  clientHeight = 480,
  cellW = 10,
  cellH = 20,
  dpr = 1,
  scale = 1,
} = {}) {
  const winListeners = new Map();
  const containerListeners = new Map();
  const state = { clientWidth, clientHeight, cellW, cellH, dpr, scale };

  function makeElement(tag) {
    const el = {
      tagName: tag.toUpperCase(),
      className: "",
      textContent: "",
      tabIndex: -1,
      style: {},
      attributes: new Map(),
      children: [],
      setAttribute(k, v) {
        this.attributes.set(k, String(v));
      },
      appendChild(child) {
        this.children.push(child);
        return child;
      },
      replaceChildren(...nodes) {
        this.children = [...nodes];
      },
      remove() {},
      getBoundingClientRect() {
        if (this.className === "ftui-cell-probe") {
          return { width: state.cellW, height: state.cellH, left: 0, top: 0 };
        }
        return { width: state.clientWidth, height: state.clientHeight, left: 0, top: 0 };
      },
    };
    return el;
  }

  const win = {
    get devicePixelRatio() {
      return state.dpr;
    },
    visualViewport: {
      get scale() {
        return state.scale;
      },
      addEventListener() {},
      removeEventListener() {},
    },
    addEventListener(type, fn) {
      if (!winListeners.has(type)) winListeners.set(type, new Set());
      winListeners.get(type).add(fn);
    },
    removeEventListener(type, fn) {
      winListeners.get(type)?.delete(fn);
    },
    dispatchEvent(event) {
      for (const fn of winListeners.get(event.type) || []) {
        fn(event);
      }
    },
  };

  const doc = {
    defaultView: win,
    createElement(tag) {
      return makeElement(tag);
    },
    createTextNode(text) {
      return { nodeType: 3, textContent: text };
    },
  };

  const container = {
    ownerDocument: doc,
    children: [],
    get clientWidth() {
      return state.clientWidth;
    },
    get clientHeight() {
      return state.clientHeight;
    },
    appendChild(child) {
      this.children.push(child);
      return child;
    },
    replaceChildren(...nodes) {
      this.children = [...nodes];
    },
    addEventListener(type, fn) {
      if (!containerListeners.has(type)) containerListeners.set(type, new Set());
      containerListeners.get(type).add(fn);
    },
    removeEventListener(type, fn) {
      containerListeners.get(type)?.delete(fn);
    },
  };

  return { state, win, doc, container };
}

class ContractMockRunner {
  constructor(cols, rows) {
    this.cols = cols;
    this.rows = rows;
    this.frame = 0n;
    this.running = true;
    this.screenIndex = 0;
    this.screens = ["FrankenTUI Dashboard", "Shakespeare Explorer"];
    this.dirty = true;
    this.lastStats = null;
    this.resizeCalls = [];
  }
  init() {
    this.dirty = true;
    this.#renderFull();
  }
  advanceTime(_dt) {
    this.dirty = true;
  }
  pushEncodedInput(json) {
    const parsed = JSON.parse(json);
    if (parsed.kind === "key" && parsed.phase === "down" && parsed.code === "Tab") {
      this.screenIndex = (this.screenIndex + 1) % this.screens.length;
      this.dirty = true;
    }
    return true;
  }
  resize(cols, rows) {
    this.cols = cols;
    this.rows = rows;
    this.resizeCalls.push({ cols, rows });
    this.dirty = true;
    return true;
  }
  step() {
    if (!this.dirty) {
      return { running: this.running, rendered: false, frame_idx: Number(this.frame) };
    }
    this.#renderFull();
    return { running: this.running, rendered: true, frame_idx: Number(this.frame) };
  }
  #renderFull() {
    const total = this.cols * this.rows;
    const cells = new Uint32Array(total * 4);
    const title = this.screens[this.screenIndex];
    for (let i = 0; i < total; i++) {
      const ch = i < title.length ? title.codePointAt(i) : 0x20;
      cells[i * 4] = 0x000000ff;
      cells[i * 4 + 1] = 0xffffffff;
      cells[i * 4 + 2] = ch;
      cells[i * 4 + 3] = i < title.length ? STYLE_FLAGS.BOLD : 0;
    }
    this.pendingPatches = {
      spans: new Uint32Array([0, total]),
      cells,
    };
    this.lastStats = {
      dirty_cells: total,
      patch_count: 1,
      bytes_uploaded: total * 16,
    };
    this.frame += 1n;
    this.dirty = false;
  }
  takeFlatPatches() {
    return (
      this.pendingPatches || {
        spans: new Uint32Array([]),
        cells: new Uint32Array([]),
      }
    );
  }
  patchStats() {
    return this.lastStats;
  }
  takeLogs() {
    return [];
  }
  frameIdx() {
    return this.frame;
  }
  destroy() {
    this.running = false;
  }
}

test("decodes_cells_and_spans", () => {
  const grid = createGridState(3, 1);
  const batch = {
    spans: new Uint32Array([0, 3]),
    cells: new Uint32Array([
      0x000000ff, 0xffffffff, 0x48, STYLE_FLAGS.BOLD,
      0x000000ff, 0xffffffff, 0x2e, 0,
      0x000000ff, 0xffffffff, 0x2e, STYLE_FLAGS.UNDERLINE,
    ]),
  };
  const decoded = decodeFlatPatches(batch, 3);
  assert.equal(decoded.length, 1);
  assert.equal(decoded[0].offset, 0);
  assert.equal(decoded[0].len, 3);

  const updated = applyPatchesToGrid(grid, batch);
  assert.equal(updated, 3);
  assert.equal(grid.toText(), "H..");
  assert.equal(grid.cells[0].bgCss, "rgb(0, 0, 0)");
  assert.equal(grid.cells[0].fgCss, "rgb(255, 255, 255)");
  assert.deepEqual(grid.cells[0].classes, ["ftui-bold"]);
  assert.deepEqual(grid.cells[2].classes, ["ftui-underline"]);
  logCase("decodes_cells_and_spans", "pass", {
    text: grid.toText(),
    bg: grid.cells[0].bgCss,
    fg: grid.cells[0].fgCss,
  });
});

test("style_flags_match_ftui_render_bit_positions", () => {
  // Exact bit layout of ftui_render::cell::StyleFlags:
  // bit 0 BOLD, bit 1 DIM, bit 2 ITALIC, bit 3 UNDERLINE,
  // bit 4 BLINK, bit 5 REVERSE/INVERSE, bit 6 STRIKETHROUGH, bit 7 HIDDEN.
  assert.equal(STYLE_FLAGS.BOLD, 0b0000_0001);
  assert.equal(STYLE_FLAGS.DIM, 0b0000_0010);
  assert.equal(STYLE_FLAGS.ITALIC, 0b0000_0100);
  assert.equal(STYLE_FLAGS.UNDERLINE, 0b0000_1000);
  assert.equal(STYLE_FLAGS.BLINK, 0b0001_0000);
  assert.equal(STYLE_FLAGS.INVERSE, 0b0010_0000);
  assert.equal(STYLE_FLAGS.STRIKETHROUGH, 0b0100_0000);
  assert.equal(STYLE_FLAGS.HIDDEN, 0b1000_0000);

  const grid = createGridState(2, 1);
  const batch = {
    spans: new Uint32Array([0, 2]),
    cells: new Uint32Array([
      0x000000ff, 0xffffffff, 0x53, 1 << 6, // STRIKETHROUGH
      0x000000ff, 0xffffffff, 0x48, 1 << 7, // HIDDEN
    ]),
  };
  applyPatchesToGrid(grid, batch);
  assert.deepEqual(grid.cells[0].classes, ["ftui-strikethrough"]);
  assert.deepEqual(grid.cells[1].classes, ["ftui-hidden"]);
  logCase("style_flags_match_ftui_render_bit_positions", "pass", {
    strikeBit: STYLE_FLAGS.STRIKETHROUGH,
    hiddenBit: STYLE_FLAGS.HIDDEN,
  });
});

test("encodes_key_event_per_contract", () => {
  const plainA = encodeKeyEvent({ key: "a", ctrlKey: false, repeat: false }, "down");
  assert.equal(
    plainA,
    '{"kind":"key","phase":"down","code":"a","mods":0,"repeat":false}',
  );

  // Bit assignment per docs/spec/wasm-showcase-runner-contract.md Section 1:
  // SHIFT = 1, ALT = 2, CTRL = 4, SUPER/META = 8.
  assert.equal(
    encodeModifiers({ shiftKey: true, altKey: false, ctrlKey: true, metaKey: false }),
    MODIFIERS.SHIFT | MODIFIERS.CTRL,
  );
  const ctrlEnterUp = JSON.parse(
    encodeKeyEvent({ key: "Enter", ctrlKey: true, shiftKey: false, repeat: false }, "up"),
  );
  assert.deepEqual(ctrlEnterUp, {
    kind: "key",
    phase: "up",
    code: "Enter",
    mods: 4,
    repeat: false,
  });
  const arrowUp = JSON.parse(encodeKeyEvent({ key: "ArrowUp" }, "down"));
  assert.equal(arrowUp.code, "Up");
  logCase("encodes_key_event_per_contract", "pass", { plainA: JSON.parse(plainA) });
});

test("computeGeometry_is_dpr_invariant", () => {
  const dpr1 = computeGeometry({
    clientWidth: 800,
    clientHeight: 480,
    cellW: 10,
    cellH: 20,
    dpr: 1,
  });
  const dpr2 = computeGeometry({
    clientWidth: 800,
    clientHeight: 480,
    cellW: 10,
    cellH: 20,
    dpr: 2,
  });
  assert.equal(dpr1.cols, 80);
  assert.equal(dpr1.rows, 24);
  assert.equal(dpr2.cols, 80);
  assert.equal(dpr2.rows, 24);

  const zero = computeGeometry({
    clientWidth: 0,
    clientHeight: 0,
    cellW: 10,
    cellH: 20,
    dpr: 1,
  });
  assert.equal(zero.cols, 1);
  assert.equal(zero.rows, 1);
  logCase("computeGeometry_is_dpr_invariant", "pass", {
    cols: dpr1.cols,
    rows: dpr1.rows,
    zeroCols: zero.cols,
    zeroRows: zero.rows,
  });
});

test("empty_batch_is_noop", () => {
  const grid = createGridState(4, 2);
  const before = grid.toText();
  const updated = applyPatchesToGrid(grid, {
    spans: new Uint32Array([]),
    cells: new Uint32Array([]),
  });
  assert.equal(updated, 0);
  assert.equal(grid.toText(), before);
  logCase("empty_batch_is_noop", "pass", { updated });
});

test("page_loads_and_renders_dashboard_and_keyboard_switches_screen", async () => {
  const { win, container } = createFakeDom({
    clientWidth: 800,
    clientHeight: 480,
    cellW: 10,
    cellH: 20,
    dpr: 1,
  });
  const host = await mountShowcase({
    container,
    RunnerClass: ContractMockRunner,
  });
  for (let i = 0; i < 60; i++) {
    host.stepOnce(16.0);
  }
  assert.ok(host.frames() >= 60);
  assert.ok(host.text().includes("FrankenTUI Dashboard"));

  const beforeText = host.text();
  win.dispatchEvent({ type: "keydown", key: "Tab", code: "Tab", repeat: false });
  for (let i = 0; i < 5; i++) {
    host.stepOnce(16.0);
  }
  assert.notEqual(host.text(), beforeText);
  assert.ok(host.text().includes("Shakespeare Explorer"));
  host.destroy();
  logCase("page_loads_and_renders_dashboard_and_keyboard_switches_screen", "pass", {
    frames: host.frames(),
  });
});

test("dpr_1_and_2_render_identical_grid_text_and_zoom_resize_repaints", async () => {
  const dom1 = createFakeDom({ clientWidth: 800, clientHeight: 480, cellW: 10, cellH: 20, dpr: 1 });
  const dom2 = createFakeDom({ clientWidth: 800, clientHeight: 480, cellW: 10, cellH: 20, dpr: 2 });
  const host1 = await mountShowcase({ container: dom1.container, RunnerClass: ContractMockRunner });
  const host2 = await mountShowcase({ container: dom2.container, RunnerClass: ContractMockRunner });

  assert.equal(host1.geometry().cols, 80);
  assert.equal(host1.geometry().rows, 24);
  assert.equal(host2.geometry().cols, 80);
  assert.equal(host2.geometry().rows, 24);
  assert.equal(host1.text(), host2.text());

  // Viewport resize changes cols/rows and triggers a full-span repaint.
  dom1.state.clientWidth = 1200;
  dom1.state.clientHeight = 800;
  dom1.win.dispatchEvent({ type: "resize" });
  host1.stepOnce(16.0);
  assert.equal(host1.geometry().cols, 120);
  assert.equal(host1.geometry().rows, 40);
  assert.equal(host1.stats().dirty_cells, 120 * 40);

  // CSS zoom changes measured cell dimensions and records a dpr_zoom event.
  const eventsBefore = host1.events.length;
  dom1.state.cellW = 15;
  dom1.state.cellH = 30;
  dom1.win.dispatchEvent({ type: "resize" });
  host1.stepOnce(16.0);
  assert.ok(host1.events.length > eventsBefore);
  assert.equal(host1.events.at(-1).event, "dpr_zoom");
  assert.equal(host1.events.at(-1).cell_w, 15);
  assert.equal(host1.geometry().cols, 80);

  host1.destroy();
  host2.destroy();
  logCase("dpr_1_and_2_render_identical_grid_text_and_zoom_resize_repaints", "pass", {
    dprZoomEvents: host1.events.length,
  });
});

test("encodes_drag_button_from_buttons_bitmask", () => {
  // During mousemove drag, DOM e.button is always 0 while e.buttons carries the bitmask.
  const rightDrag = JSON.parse(
    encodeMouseEvent({ clientX: 20, clientY: 40, button: 0, buttons: 2 }, "drag"),
  );
  assert.equal(rightDrag.button, 2);
  const middleDrag = JSON.parse(
    encodeMouseEvent({ clientX: 20, clientY: 40, button: 0, buttons: 4 }, "drag"),
  );
  assert.equal(middleDrag.button, 1);
  const leftDrag = JSON.parse(
    encodeMouseEvent({ clientX: 20, clientY: 40, button: 0, buttons: 1 }, "drag"),
  );
  assert.equal(leftDrag.button, 0);
});

test("host_lifecycle_guards_resize_focus_preventDefault_clipboard_and_a11y_prefs", async () => {
  const dom = createFakeDom({ clientWidth: 800, clientHeight: 480, cellW: 10, cellH: 20 });
  const mqls = new Map();
  dom.win.matchMedia = (query) => {
    const listeners = new Set();
    const mql = {
      media: query,
      matches: query.includes("prefers-reduced-motion"),
      addEventListener(type, fn) {
        if (type === "change") listeners.add(fn);
      },
      removeEventListener(type, fn) {
        if (type === "change") listeners.delete(fn);
      },
      fire(nextMatches) {
        this.matches = nextMatches;
        for (const fn of listeners) fn({ matches: nextMatches });
      },
      listenerCount: () => listeners.size,
    };
    mqls.set(query, mql);
    return mql;
  };
  const writtenClip = [];
  dom.win.navigator = {
    clipboard: {
      writeText: (text) => {
        writtenClip.push(text);
        return Promise.resolve();
      },
      readText: () => Promise.resolve("from-clipboard"),
    },
  };
  let focusedEl = null;
  const origCreate = dom.doc.createElement.bind(dom.doc);
  dom.doc.createElement = (tag) => {
    const el = origCreate(tag);
    el.focus = () => {
      focusedEl = el;
    };
    return el;
  };
  Object.defineProperty(dom.doc, "activeElement", {
    get: () => focusedEl,
  });

  const a11yCalls = [];
  const a11yEnabledCalls = [];
  const pushedInputs = [];
  class FullContractRunner extends ContractMockRunner {
    constructor(cols, rows) {
      super(cols, rows);
      this.rejectResize = false;
      this.pendingClipboard = [{ kind: "set", text: "copied" }, { kind: "get" }];
    }
    setAccessibilityEnabled(enabled) {
      a11yEnabledCalls.push(Boolean(enabled));
    }
    setAccessibilityPreferences(r, hc, fc) {
      a11yCalls.push({ r, hc, fc });
    }
    takeClipboardRequests() {
      return this.pendingClipboard.splice(0);
    }
    pushEncodedInput(json) {
      pushedInputs.push(JSON.parse(json));
      return super.pushEncodedInput(json);
    }
    resize(cols, rows) {
      if (this.rejectResize) return false;
      return super.resize(cols, rows);
    }
  }

  const host = await mountShowcase({ container: dom.container, RunnerClass: FullContractRunner });
  assert.deepEqual(a11yEnabledCalls, [true]);
  // Initial matchMedia sync happened on mount.
  assert.deepEqual(a11yCalls, [{ r: true, hc: false, fc: false }]);
  mqls.get("(prefers-contrast: more)").fire(true);
  assert.deepEqual(a11yCalls.at(-1), { r: true, hc: true, fc: false });

  // Rejected resize must not replace DOM <pre> or update geometry.
  const preBefore = dom.container.children[0];
  preBefore.focus();
  host.runner.rejectResize = true;
  dom.state.clientWidth = 1000;
  assert.equal(host.recomputeMetrics(), false);
  assert.equal(dom.container.children[0], preBefore);
  assert.equal(host.geometry().cols, 80);

  // Accepted resize preserves focus on the new <pre>.
  host.runner.rejectResize = false;
  assert.equal(host.recomputeMetrics(), true);
  assert.notEqual(dom.container.children[0], preBefore);
  assert.equal(dom.doc.activeElement, dom.container.children[0]);

  // Handled navigation keys call preventDefault().
  let prevented = false;
  dom.win.dispatchEvent({
    type: "keydown",
    key: "Tab",
    code: "Tab",
    preventDefault() {
      prevented = true;
    },
  });
  assert.equal(prevented, true);

  // stepOnce drains clipboard requests and pushes clipboard read back as input.
  host.stepOnce(16.0);
  await Promise.resolve();
  assert.deepEqual(writtenClip, ["copied"]);
  assert.ok(
    pushedInputs.some((ev) => ev.kind === "clipboard" && ev.text === "from-clipboard"),
    "clipboard read must push kind:clipboard input",
  );

  // Destroy cleans up matchMedia listeners and blocks subsequent recomputeMetrics.
  host.destroy();
  for (const mql of mqls.values()) {
    assert.equal(mql.listenerCount(), 0);
  }
  dom.state.clientWidth = 640;
  assert.equal(host.recomputeMetrics(), false);
});

test("host_drains_a11y_updates_and_wires_locale_gestures_and_screen_navigation", async () => {
  const dom = createFakeDom({ clientWidth: 800, clientHeight: 480, cellW: 10, cellH: 20 });
  dom.win.navigator = { language: "ar-EG" };
  const langListeners = new Set();
  const origAdd = dom.win.addEventListener.bind(dom.win);
  const origRemove = dom.win.removeEventListener.bind(dom.win);
  dom.win.addEventListener = (type, fn) => {
    if (type === "languagechange") langListeners.add(fn);
    return origAdd(type, fn);
  };
  dom.win.removeEventListener = (type, fn) => {
    if (type === "languagechange") langListeners.delete(fn);
    return origRemove(type, fn);
  };

  class ExtendedContractRunner extends ContractMockRunner {
    constructor(cols, rows) {
      super(cols, rows);
      this._locale = "en";
      this._gestures = false;
      this._a11ySeq = 0;
      this._slugs = ["dashboard", "shakespeare", "notifications"];
    }
    setLocale(tag) {
      this._locale = String(tag);
    }
    locale() {
      return this._locale;
    }
    setGesturesEnabled(enabled) {
      this._gestures = Boolean(enabled);
    }
    gesturesEnabled() {
      return this._gestures;
    }
    gotoScreen(idx) {
      if (idx < 0 || idx >= this._slugs.length) return false;
      this.screenIdx = idx;
      this.dirty = true;
      return true;
    }
    gotoScreenSelector(sel) {
      const idx = this._slugs.indexOf(String(sel));
      return idx >= 0 ? this.gotoScreen(idx) : false;
    }
    screenSlugs() {
      return [...this._slugs];
    }
    takeAccessibilityUpdateJson() {
      this._a11ySeq += 1;
      return JSON.stringify({
        frame_id: String(this.frame),
        seq: this._a11ySeq,
        mirror: `screen=${this._slugs[this.screenIdx] || "unknown"}`,
        speech: [],
      });
    }
  }

  const receivedUpdates = [];
  const host = await mountShowcase({
    container: dom.container,
    gestures: true,
    onAccessibilityUpdate: (u) => receivedUpdates.push(u),
    RunnerClass: ExtendedContractRunner,
  });

  // Initial locale synced from navigator.language, gestures enabled, and init a11y drained.
  assert.equal(host.locale(), "ar-EG");
  assert.equal(host.gesturesEnabled(), true);
  assert.equal(receivedUpdates.length, 1);
  assert.equal(host.accessibilityUpdate()?.seq, 1);

  // Even when <html lang="en"> is present on a real page, languagechange updates from navigator.language.
  dom.doc.documentElement = { lang: "en" };
  dom.win.navigator.language = "he-IL";
  dom.win.dispatchEvent({ type: "languagechange" });
  assert.equal(host.locale(), "he-IL");

  // Null/blank setLocale calls are ignored and do not detach languagechange.
  host.setLocale(null);
  host.setLocale("   ");
  assert.equal(host.locale(), "he-IL");
  assert.equal(langListeners.size, 1);

  // Explicit setters and navigation helpers work, and explicit setLocale detaches browser languagechange.
  host.setLocale("fr");
  assert.equal(host.locale(), "fr");
  dom.win.navigator.language = "de-DE";
  dom.win.dispatchEvent({ type: "languagechange" });
  assert.equal(host.locale(), "fr");
  assert.equal(langListeners.size, 0);
  host.setGesturesEnabled(false);
  assert.equal(host.gesturesEnabled(), false);
  assert.deepEqual(host.screenSlugs(), ["dashboard", "shakespeare", "notifications"]);
  assert.equal(host.gotoScreenSelector("notifications"), true);
  assert.equal(host.gotoScreen(Number.NaN), false);
  assert.equal(host.gotoScreen("foo"), false);
  assert.equal(host.gotoScreen(-1), false);
  assert.equal(host.gotoScreen(1), true);

  // Rendered step drains subsequent accessibility updates.
  host.stepOnce(16.0);
  assert.equal(receivedUpdates.length, 2);
  assert.equal(host.accessibilityUpdate()?.seq, 2);

  // destroy() unsubscribes languagechange listener and clears retained a11y update.
  host.destroy();
  assert.equal(langListeners.size, 0);
  assert.equal(host.accessibilityUpdate(), null);

  // Caller callback errors from onAccessibilityUpdate must propagate rather than be swallowed.
  let throwOnUpdate = false;
  const errHost = await mountShowcase({
    container: dom.container,
    onAccessibilityUpdate: () => {
      if (throwOnUpdate) {
        throw new Error("callback-boom");
      }
    },
    RunnerClass: ExtendedContractRunner,
  });
  throwOnUpdate = true;
  errHost.gotoScreen(1);
  assert.throws(() => errHost.stepOnce(16.0), /callback-boom/);
  errHost.destroy();
});

test("host_cleans_up_on_mount_failure_and_trims_locale_and_selector", async () => {
  const dom = createFakeDom({ clientWidth: 800, clientHeight: 480, cellW: 10, cellH: 20 });
  dom.doc.documentElement = { lang: "  ar-EG  " };
  dom.win.navigator = { language: "  fr-FR  " };
  const mqlListeners = new Set();
  dom.win.matchMedia = () => ({
    matches: false,
    addEventListener(type, fn) {
      if (type === "change") mqlListeners.add(fn);
    },
    removeEventListener(type, fn) {
      if (type === "change") mqlListeners.delete(fn);
    },
  });
  const langListeners = new Set();
  const origAdd = dom.win.addEventListener.bind(dom.win);
  const origRemove = dom.win.removeEventListener.bind(dom.win);
  dom.win.addEventListener = (type, fn) => {
    if (type === "languagechange") langListeners.add(fn);
    return origAdd(type, fn);
  };
  dom.win.removeEventListener = (type, fn) => {
    if (type === "languagechange") langListeners.delete(fn);
    return origRemove(type, fn);
  };

  let destroyedCount = 0;
  class FailingA11yRunner extends ContractMockRunner {
    setLocale() {}
    setAccessibilityPreferences() {}
    takeAccessibilityUpdateJson() {
      return JSON.stringify({ seq: 1 });
    }
    destroy() {
      destroyedCount += 1;
      super.destroy();
    }
  }

  await assert.rejects(
    mountShowcase({
      container: dom.container,
      RunnerClass: FailingA11yRunner,
      onAccessibilityUpdate: () => {
        throw new Error("init-a11y-boom");
      },
    }),
    /init-a11y-boom/,
  );
  assert.equal(destroyedCount, 1, "failed mount must destroy runner");
  assert.equal(mqlListeners.size, 0, "failed mount must detach matchMedia listeners");
  assert.equal(langListeners.size, 0, "failed mount must detach languagechange listener");

  const seenLocales = [];
  const seenSelectors = [];
  class TrimmingRunner extends ContractMockRunner {
    setLocale(tag) {
      seenLocales.push(tag);
      this._locale = tag;
    }
    locale() {
      return this._locale;
    }
    gotoScreenSelector(sel) {
      seenSelectors.push(sel);
      return sel === "notifications";
    }
  }
  const host = await mountShowcase({
    container: dom.container,
    RunnerClass: TrimmingRunner,
  });
  assert.equal(host.locale(), "ar-EG");
  dom.win.dispatchEvent({ type: "languagechange" });
  assert.equal(host.locale(), "fr-FR");
  assert.deepEqual(seenLocales, ["ar-EG", "fr-FR"]);

  assert.equal(host.gotoScreenSelector(null), false);
  assert.equal(host.gotoScreenSelector(undefined), false);
  assert.equal(host.gotoScreenSelector("   "), false);
  assert.equal(host.gotoScreenSelector(" notifications "), true);
  assert.deepEqual(seenSelectors, ["notifications"]);
  host.destroy();

  // Pre-init setter throw must still destroy the constructed WASM runner.
  let preInitDestroyed = false;
  class PreInitFailingRunner extends ContractMockRunner {
    setLocale() {
      throw new Error("setLocale boom");
    }
    destroy() {
      preInitDestroyed = true;
    }
  }
  await assert.rejects(
    mountShowcase({ container: dom.container, RunnerClass: PreInitFailingRunner }),
    /setLocale boom/,
  );
  assert.equal(preInitDestroyed, true, "pre-init setter failure must destroy runner");
});

