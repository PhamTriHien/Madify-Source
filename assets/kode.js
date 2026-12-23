// Mengambil skrip yang didaftarkan sebagai teks (bukan berkas) dari ekstensinya, lalu menjalankannya.
(() => {
  if (globalThis.__madifyKode) return;
  Object.defineProperty(globalThis, '__madifyKode', { value: true });
  const at = (when, f) => {
    if (when === 'document_start' || document.readyState === 'complete') return f();
    if (when === 'document_end') return document.readyState === 'loading' ? document.addEventListener('DOMContentLoaded', f, { once: true }) : f();
    addEventListener('load', f, { once: true });
  };
  const p = chrome.runtime.connect({ name: 'madify-skrip' });
  p.onMessage.addListener(m => {
    if (!m?.madifySkrip) return;
    p.disconnect();
    for (const s of m.madifySkrip) at(s.runAt, () => s.code.forEach(c => __madifySkrip.run(s.main, c)));
  });
})();
