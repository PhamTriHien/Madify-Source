// Penyesuai Madify untuk ekstensi. Di WebView2 setiap tab adalah "jendela" tersendiri dan popup ekstensi
// dihitung sebagai tab, jadi tanpa ini ekstensi mengira popup-nya sendiri adalah halaman yang sedang dibuka.
(() => {
  if (globalThis.__madify_native_ext__) return;
  if (self.location.protocol !== 'chrome-extension:') return;
  const c = globalThis.chrome;
  if (!c?.runtime?.getManifest || c.runtime.__madify) return;
  try { Object.defineProperty(c.runtime, '__madify', { value: true }); } catch { return; }
  const KLIK = c.runtime.getURL('madify-klik.html');

  // Halaman pembawa pesan "ikon diklik" untuk ekstensi tanpa popup. Isi kosongnya supaya
  // pendengar milik ekstensi yang memeriksa method/type/action tidak tersandung.
  if (self.document && self.location.href === KLIK) {
    c.runtime.sendMessage({ madify: 'klik', method: '', type: '', action: '' }).catch(() => {}).finally(() => self.close());
    return;
  }
  // Pengganti chrome.userScripts, yang tidak tersedia di WebView2. Berkas didaftarkan sebagai skrip konten
  // biasa; teks disimpan di sini dan diambil `madify-kode.js` di tiap halaman. Lihat `madify-skrip.js`.
  const S = c.scripting;
  if (c.runtime.getManifest().permissions?.includes('userScripts') && S?.registerContentScripts && !c.userScripts) {
    const PRE = 'madify-us:', KODE = 'madify-kode', RUN = 'madify-skrip.js', BOX = 'https://madify.invalid/us';
    const box = async () => (await caches.open('madify')).match(BOX).then(r => (r ? r.json() : [])).catch(() => []);
    const save = async l => (await caches.open('madify')).put(BOX, new Response(JSON.stringify(l)));
    let lock = Promise.resolve();
    const turn = f => (lock = lock.catch(() => {}).then(f));
    const isFile = s => s.js.every(j => j.file);
    const glob = g => new RegExp('^' + g.replace(/[.+^${}()|[\]\\]/g, '\\$&').replace(/\*/g, '.*').replace(/\?/g, '.') + '$');
    const match = (p, url) => {
      if (p === '<all_urls>') return /^(https?|file|ftp):/.test(url);
      const m = /^(\*|[a-z]+):\/\/(\*|(?:\*\.)?[^/*]*)(\/.*)$/i.exec(p), u = new URL(url);
      if (!m) return false;
      const host = m[2] === '*' || (m[2].startsWith('*.') ? u.hostname === m[2].slice(2) || u.hostname.endsWith(m[2].slice(1)) : m[2] === u.hostname || m[2] === u.host);
      return (m[1] === '*' ? /^https?:$/.test(u.protocol) : u.protocol === m[1] + ':') && host && glob(m[3]).test(u.pathname + u.search);
    };
    const hits = (s, url, top) => {
      const inc = s.matches || [], g = s.includeGlobs || [];
      return (top || s.allFrames) && (inc.some(p => match(p, url)) || g.some(p => glob(p).test(url)))
        && !(s.excludeMatches || []).some(p => match(p, url)) && !(s.excludeGlobs || []).some(p => glob(p).test(url));
    };
    const native = s => ({
      id: PRE + s.id, js: s.world === 'MAIN' ? s.js.map(j => j.file) : [RUN, ...s.js.map(j => j.file)], matches: s.matches?.length ? s.matches : ['<all_urls>'],
      ...(s.excludeMatches?.length ? { excludeMatches: s.excludeMatches } : {}), allFrames: !!s.allFrames,
      runAt: s.runAt || 'document_idle', world: s.world === 'MAIN' ? 'MAIN' : 'ISOLATED', persistAcrossSessions: true,
    });
    const ours = async () => (await S.getRegisteredContentScripts()).filter(s => s.id === KODE || s.id.startsWith(PRE)).map(s => s.id);
    // Samakan daftar di mesin web dengan daftar kita.
    const sync = async (l, renew = []) => {
      const have = await ours(), want = l.filter(isFile).map(native);
      if (l.some(s => !isFile(s))) want.push({ id: KODE, js: [RUN, 'madify-kode.js'], matches: ['<all_urls>'], allFrames: true, runAt: 'document_start', persistAcrossSessions: true });
      const drop = have.filter(id => !want.some(w => w.id === id) || renew.includes(id));
      if (drop.length) await S.unregisterContentScripts({ ids: drop });
      const add = want.filter(w => !have.includes(w.id) || drop.includes(w.id));
      if (add.length) await S.registerContentScripts(add);
      await save(l);
    };
    const pick = (l, f) => (f?.ids ? l.filter(s => f.ids.includes(s.id)) : l);
    const both = f => (...a) => {
      const back = typeof a[a.length - 1] === 'function' ? a.pop() : null, p = turn(() => f(...a));
      return back ? void p.then(back, () => back()) : p;
    };
    const api = {
      ExecutionWorld: { MAIN: 'MAIN', USER_SCRIPT: 'USER_SCRIPT' },
      configureWorld: both(async () => {}), resetWorldConfiguration: both(async () => {}), getWorldConfigurations: both(async () => []),
      getScripts: both(async f => pick(await box(), f)),
      register: both(async add => {
        const l = await box(), twin = add.find((s, i) => l.concat(add.slice(0, i)).some(o => o.id === s.id));
        if (twin) throw new Error(`Duplicate script ID '${twin.id}'`);
        await sync(l.concat(add));
      }),
      update: both(async up => {
        const l = await box();
        for (const s of up) if (!l.some(o => o.id === s.id)) throw new Error(`Script with ID '${s.id}' does not exist`);
        await sync(l.map(o => ({ ...o, ...up.find(s => s.id === o.id) })), up.map(s => PRE + s.id));
      }),
      unregister: both(async f => { const l = await box(), gone = pick(l, f); await sync(l.filter(s => !gone.includes(s))); }),
    };
    try {
      Object.defineProperty(c, 'userScripts', { value: api, configurable: true, enumerable: true });
      // Pesan dari dunia skrip datang lewat jalur biasa.
      if (!c.runtime.onUserScriptMessage) Object.defineProperty(c.runtime, 'onUserScriptMessage', { value: c.runtime.onMessage, configurable: true });
      if (!c.runtime.onUserScriptConnect) Object.defineProperty(c.runtime, 'onUserScriptConnect', { value: c.runtime.onConnect, configurable: true });
    } catch {}
    if (!self.document) {
      c.runtime.onConnect.addListener(p => {
        if (p.name !== 'madify-skrip' || !p.sender?.url) return;
        const { url, frameId } = p.sender;
        turn(box).then(l => p.postMessage({ madifySkrip: l.filter(s => !isFile(s) && hits(s, url, frameId === 0))
          .map(s => ({ runAt: s.runAt || 'document_idle', main: s.world === 'MAIN', code: s.js.map(j => j.code || '') })) })).catch(() => {});
      });
    }
  }

  const T = c.tabs, W = c.windows;
  if (!T?.query) return;
  const m = c.runtime.getManifest(), base = u => (u || '').split(/[?#]/)[0];
  const POP = m.action?.default_popup ? base(c.runtime.getURL(m.action.default_popup)) : '';
  const ours = t => { const u = base(t.url || t.pendingUrl); return u !== '' && (u === POP || u === KLIK); };
  const raw = {};
  for (const n of ['query', 'get', 'getCurrent', 'create', 'update', 'reload', 'goBack', 'goForward', 'captureVisibleTab']) raw[n] = T[n]?.bind(T);
  for (const n of ['get', 'getCurrent', 'getLastFocused', 'getAll', 'create']) raw['w' + n] = W?.[n]?.bind(W);

  const all = async () => (await raw.query({})).filter(t => !ours(t));
  // Tab yang terakhir ditampilkan Madify adalah tab yang sedang dilihat pengguna.
  const newest = l => l.reduce((a, t) => (!a || (t.lastAccessed || 0) > (a.lastAccessed || 0) ? t : a), undefined);
  const active = async () => newest(await all());
  const norm = (t, a) => t && { ...t, windowId: a ? a.windowId : t.windowId, active: t.id === a?.id, highlighted: t.id === a?.id, selected: t.id === a?.id };

  // Fungsi pengganti: mendukung gaya Promise maupun callback.
  const put = (o, n, f) => {
    if (!o?.[n]) return;
    try {
      o[n] = (...a) => {
        const cb = typeof a[a.length - 1] === 'function' ? a.pop() : null;
        const p = f(...a);
        if (!cb) return p;
        p.then(v => cb(v), () => cb());
      };
    } catch {}
  };
  // WebView2 tidak punya dialog izin tambahan, jadi permintaannya menggantung selamanya.
  // Jawab langsung: izin yang sudah disetujui saat memasang berarti ya, selain itu tidak.
  const R = c.permissions;
  if (R?.request && R.contains) {
    const has = R.contains.bind(R);
    put(R, 'request', async (p = {}) => has(p));
  }

  // Fungsi asli dengan argumen yang dilengkapi; callback diteruskan supaya runtime.lastError tetap benar.
  const pass = (n, fill) => {
    if (!raw[n]) return;
    try {
      T[n] = (...a) => {
        const cb = typeof a[a.length - 1] === 'function' ? a.pop() : null;
        const p = active().then(t => fill(t, a));
        if (!cb) return p.then(a => raw[n](...a));
        p.then(a => raw[n](...a, cb));
      };
    } catch {}
  };

  put(T, 'query', async (info = {}) => {
    const { active: on, highlighted: hi, currentWindow, lastFocusedWindow, windowId, windowType, index, ...rest } = info;
    const a = await active();
    let l = (await raw.query(rest)).filter(t => !ours(t)).map(t => norm(t, a));
    if (on !== undefined) l = l.filter(t => t.active === on);
    if (hi !== undefined) l = l.filter(t => t.highlighted === hi);
    return l;
  });
  put(T, 'get', async id => norm(await raw.get(id), await active()));
  put(T, 'getCurrent', async () => { const t = await raw.getCurrent(); return t && !ours(t) ? norm(t, await active()) : undefined; });

  const tabId = (t, a) => {
    if (typeof a[0] === 'number') return a;
    if (a[0] === null || a[0] === undefined) a = a.slice(1);
    return t ? [t.id, ...a] : a;
  };
  for (const n of ['update', 'reload', 'goBack', 'goForward']) pass(n, tabId);
  pass('captureVisibleTab', (t, a) => {
    const o = a.find(x => x && typeof x === 'object');
    return [...(t ? [t.windowId] : []), ...(o ? [o] : [])];
  });

  // Tanpa tab tujuan, mesin web merekam popup-nya sendiri. Isi dengan tab yang sedang dilihat.
  const C = c.tabCapture, streamId = C?.getMediaStreamId?.bind(C);
  if (streamId) {
    try {
      C.getMediaStreamId = (...a) => {
        const cb = typeof a[a.length - 1] === 'function' ? a.pop() : null;
        const o = { ...a[0] };
        const p = (typeof o.targetTabId === 'number' ? Promise.resolve() : active().then(t => { if (t) o.targetTabId = t.id; else delete o.targetTabId; })).then(() => o);
        if (!cb) return p.then(o => streamId(o));
        p.then(o => streamId(o, cb));
      };
    } catch {}
    // `capture` tidak bisa diberi tahu tab mana, jadi dibuat ulang dari dua langkah penyusunnya.
    put(C, 'capture', async (o = {}) => {
      const t = await active();
      const id = await streamId(t ? { targetTabId: t.id } : {});
      const src = x => ({ mandatory: { ...x?.mandatory, chromeMediaSource: 'tab', chromeMediaSourceId: id }, ...(x?.optional ? { optional: x.optional } : {}) });
      return navigator.mediaDevices.getUserMedia({
        audio: o.audio ? src(o.audioConstraints) : false,
        video: o.video ? src(o.videoConstraints) : false,
      });
    });
  }

  // WebView2 membuka tabnya tetapi tidak mengembalikan datanya.
  const born = async open => {
    const old = new Set((await raw.query({})).map(t => t.id));
    const r = await open();
    if (r) return { r };
    for (let i = 0; i < 60; i++) {
      const t = (await all()).filter(t => !old.has(t.id)).pop();
      if (t) return { t };
      await new Promise(r => setTimeout(r, 50));
    }
    return {};
  };
  put(T, 'create', async (o = {}) => { const { r, t } = await born(() => raw.create(o)); return r || norm(t, t); });
  if (!W) return;
  const win = async (o, a) => {
    a = a || await active();
    const w = (a && await raw.wget(a.windowId).catch(() => null)) || {};
    return { ...w, type: 'normal', focused: true, ...(o?.populate ? { tabs: (await all()).map(t => norm(t, a)) } : {}) };
  };
  put(W, 'getCurrent', o => win(o));
  put(W, 'getLastFocused', o => win(o));
  put(W, 'getAll', async o => [await win(o)]);
  put(W, 'get', async (id, o) => { await raw.wget(id); return win(o); });
  put(W, 'create', async (o = {}) => { const { r, t } = await born(() => raw.wcreate(o)); return r || (t && { ...(await win(null, t)), tabs: [norm(t, t)] }); });

  if (!self.document) {
    c.runtime.onMessage.addListener((x, from) => {
      if (x?.madify !== 'klik' || base(from.url) !== KLIK) return;
      active().then(a => { if (a) c.action?.onClicked?.dispatch?.(norm(a, a)); });
    });
  }
})();
