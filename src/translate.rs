//! Penerjemah halaman dan teks pilihan, memakai layanan Google Translate. Ditulis oleh PhamTriHien
//! (Madify-Source PR #2). Teks dikirim ke Google hanya saat pengguna meminta terjemahan, dan skripnya
//! baru dipasang ke halaman saat itu juga, kecuali terjemahan cepat dinyalakan.
use crate::google::http;
use crate::lang::{code, tr};
use std::sync::atomic::{AtomicUsize, Ordering};
use serde::Serialize;
use serde_json::{json, Value};

pub const TARGETS: [(&str, &str); 10] = [
    ("vi", "Tiếng Việt"),
    ("en", "English"),
    ("id", "Indonesia"),
    ("es", "Español"),
    ("zh-CN", "中文"),
    ("ja", "日本語"),
    ("ko", "한국어"),
    ("fr", "Français"),
    ("de", "Deutsch"),
    ("ar", "العربية"),
];

const BATCH_MAX_ITEMS: usize = 32;
const BATCH_MAX_BYTES: usize = 6_000;
/// Permintaan yang dilayani bersamaan; halaman tidak boleh memicu thread tanpa batas.
const JOBS: usize = 4;
const QUICK_MAX_CHARS: usize = 1_200;

fn find(want: &str) -> Option<&'static str> {
    TARGETS.iter().find(|(c, _)| c.eq_ignore_ascii_case(want)).map(|(c, _)| *c)
}

/// Bahasa tujuan. Kosong atau tidak dikenal: ikut bahasa antarmuka Madify.
pub fn valid_target(want: &str) -> &'static str {
    find(want).or_else(|| find(code())).or_else(|| find(code().split('-').next()?)).unwrap_or("en")
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DictEntry {
    pub pos: String,
    pub terms: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct QuickRes {
    pub text: String,
    pub src: String,
    pub tl: String,
    pub phonetic: String,
    pub dict: Vec<DictEntry>,
}

fn form_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn chunk_indices(texts: &[String], max_items: usize, max_bytes: usize) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut start = 0;
    while start < texts.len() {
        let mut end = start;
        let mut bytes = 0usize;
        while end < texts.len() && end - start < max_items {
            let add = texts[end].len() + 3;
            if end > start && bytes + add > max_bytes {
                break;
            }
            bytes += add;
            end += 1;
        }
        ranges.push((start, end));
        start = end;
    }
    ranges
}

fn parse_batch(raw: &[u8], expected: usize) -> Result<(Vec<String>, String), String> {
    let v: Value = serde_json::from_slice(raw).map_err(|e| e.to_string())?;
    let arr = v.as_array().ok_or("invalid batch response")?;
    if arr.len() != expected {
        return Err(format!("batch count mismatch: expected {expected}, got {}", arr.len()));
    }
    let mut out = Vec::with_capacity(expected);
    let mut src = String::new();
    for item in arr {
        match item {
            Value::Array(pair) => {
                let tr = pair.first().and_then(Value::as_str).unwrap_or("").to_string();
                if src.is_empty() {
                    if let Some(s) = pair.get(1).and_then(Value::as_str).filter(|s| !s.is_empty()) {
                        src = s.to_string();
                    }
                }
                out.push(tr);
            }
            Value::String(s) => out.push(s.clone()),
            _ => return Err("unexpected batch item".into()),
        }
    }
    Ok((out, src))
}

fn split_ws(s: &str) -> (&str, &str, &str) {
    let trimmed_start = s.trim_start();
    let lead = &s[..s.len() - trimmed_start.len()];
    let core = trimmed_start.trim_end();
    let trail = &trimmed_start[core.len()..];
    (lead, core, trail)
}

pub fn translate_batch(texts: &[String], target: &str) -> Result<(Vec<String>, String), String> {
    let tl = valid_target(target);
    let mut out = texts.to_vec();
    let mut send_idx = Vec::new();
    let mut encoded = Vec::new();
    let mut affixes = Vec::new();
    for (i, t) in texts.iter().enumerate() {
        let (lead, core, trail) = split_ws(t);
        if core.is_empty() {
            continue;
        }
        send_idx.push(i);
        encoded.push(form_encode(core));
        affixes.push((lead, trail));
    }
    if send_idx.is_empty() {
        return Ok((out, String::new()));
    }
    let url = format!("https://translate.googleapis.com/translate_a/t?client=gtx&sl=auto&tl={tl}");
    let mut detected = String::new();
    for (start, end) in chunk_indices(&encoded, BATCH_MAX_ITEMS, BATCH_MAX_BYTES) {
        let body = encoded[start..end].iter().map(|q| format!("q={q}")).collect::<Vec<_>>().join("&");
        let raw = http("POST", &url, "Content-Type: application/x-www-form-urlencoded; charset=utf-8", body.as_bytes())?;
        let (items, src) = parse_batch(&raw, end - start)?;
        if detected.is_empty() && !src.is_empty() {
            detected = src;
        }
        for ((pos, tr), (lead, trail)) in send_idx[start..end].iter().zip(items).zip(&affixes[start..end]) {
            out[*pos] = format!("{lead}{tr}{trail}");
        }
    }
    Ok((out, detected))
}

fn parse_quick(raw: &[u8], tl: &str) -> Result<QuickRes, String> {
    let v: Value = serde_json::from_slice(raw).map_err(|e| e.to_string())?;
    let mut text = String::new();
    let mut phonetic = String::new();
    if let Some(segs) = v.get(0).and_then(Value::as_array) {
        for seg in segs {
            if let Some(t) = seg.get(0).and_then(Value::as_str) {
                text.push_str(t);
            }
            if phonetic.is_empty() {
                let p = seg
                    .get(3)
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| seg.get(2).and_then(Value::as_str).filter(|s| !s.trim().is_empty()));
                if let Some(p) = p {
                    phonetic = p.trim().to_string();
                }
            }
        }
    }
    let src = v.get(2).and_then(Value::as_str).unwrap_or("").to_string();
    let mut dict = Vec::new();
    if let Some(entries) = v.get(1).and_then(Value::as_array) {
        for entry in entries.iter().take(3) {
            let pos = entry.get(0).and_then(Value::as_str).unwrap_or("").trim().to_string();
            let terms: Vec<String> = entry
                .get(1)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .take(5)
                .collect();
            if !pos.is_empty() && !terms.is_empty() {
                dict.push(DictEntry { pos, terms });
            }
        }
    }
    Ok(QuickRes { text, src, tl: tl.to_string(), phonetic, dict })
}

fn same_lang(a: &str, b: &str) -> bool {
    let base = |s: &str| s.split('-').next().unwrap_or(s).to_ascii_lowercase();
    !a.is_empty() && base(a) == base(b)
}

fn fetch_quick(text: &str, tl: &str) -> Result<QuickRes, String> {
    let url = format!("https://translate.googleapis.com/translate_a/single?client=gtx&sl=auto&tl={tl}&dt=t&dt=bd&dt=rm");
    let body = format!("q={}", form_encode(text));
    let raw = http("POST", &url, "Content-Type: application/x-www-form-urlencoded; charset=utf-8", body.as_bytes())?;
    parse_quick(&raw, tl)
}

pub fn translate_quick(text: &str, target: &str, auto_flip: bool) -> Result<QuickRes, String> {
    let clipped: String = text.trim().chars().take(QUICK_MAX_CHARS).collect();
    if clipped.is_empty() {
        return Err("empty text".into());
    }
    let tl = valid_target(target);
    let res = fetch_quick(&clipped, tl)?;
    if auto_flip && same_lang(&res.src, tl) {
        let alt = if same_lang(tl, "en") { valid_target("") } else { "en" };
        if alt != tl {
            if let Ok(flipped) = fetch_quick(&clipped, alt) {
                return Ok(flipped);
            }
        }
    }
    Ok(res)
}

pub fn handle_req(raw: &str) -> Option<String> {
    let v: Value = serde_json::from_str(raw).ok()?;
    if v.get("__madify_tr").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let kind = v.get("kind").and_then(Value::as_str)?;
    let rid = v.get("rid").and_then(Value::as_u64).unwrap_or(0);
    let gen = v.get("gen").and_then(Value::as_u64).unwrap_or(0);
    let tl = v.get("tl").and_then(Value::as_str).unwrap_or("");
    // Pengaman: dilepas otomatis saat fungsi ini selesai.
    struct Job;
    impl Drop for Job {
        fn drop(&mut self) {
            RUNNING.fetch_sub(1, Ordering::Relaxed);
        }
    }
    static RUNNING: AtomicUsize = AtomicUsize::new(0);
    let full = RUNNING.fetch_add(1, Ordering::Relaxed) >= JOBS;
    let _job = Job;
    if full {
        return Some(json!({ "__madify_tr": true, "kind": kind, "rid": rid, "gen": gen, "err": "busy" }).to_string());
    }
    let reply = match kind {
        "batch" => {
            let texts: Vec<String> = v
                .get("texts")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .take(BATCH_MAX_ITEMS + 1)
                .map(String::from)
                .collect();
            match translate_batch(&texts, tl) {
                Ok((items, src)) => json!({ "__madify_tr": true, "kind": "batch", "rid": rid, "gen": gen, "items": items, "src": src }),
                Err(e) => json!({ "__madify_tr": true, "kind": "batch", "rid": rid, "gen": gen, "err": e }),
            }
        }
        "quick" => {
            let text = v.get("text").and_then(Value::as_str).unwrap_or("");
            let auto_flip = v.get("auto").and_then(Value::as_bool).unwrap_or(true);
            match translate_quick(text, tl, auto_flip) {
                Ok(res) => json!({ "__madify_tr": true, "kind": "quick", "rid": rid, "gen": gen, "res": res }),
                Err(e) => json!({ "__madify_tr": true, "kind": "quick", "rid": rid, "gen": gen, "err": e }),
            }
        }
        _ => return None,
    };
    Some(reply.to_string())
}

pub fn init_js(target: &str, quick: bool, dark: bool) -> String {
    let langs: Vec<Value> = TARGETS.iter().map(|(c, n)| json!({ "c": c, "n": n })).collect();
    let cfg = json!({
        "tl": valid_target(target),
        "quick": quick,
        "dark": dark,
        "langs": langs,
        "fail": tr("Terjemahan gagal"),
        "listen": tr("Dengarkan"),
        "copy": tr("Salin"),
        "close": tr("Tutup"),
    });
    BRIDGE_JS.replace("__MADIFY_TR_CFG__", &cfg.to_string())
}

const BRIDGE_JS: &str = r###"(()=>{
try{
if(window.__madifyTrInit||window.top!==window||!/^https?:$/i.test(location.protocol)||!window.chrome||!window.chrome.webview)return;
window.__madifyTrInit=true;
const CFG=__MADIFY_TR_CFG__;
const LANGS=CFG.langs||[];
const SKIP_TAG=new Set(['SCRIPT','STYLE','NOSCRIPT','TEXTAREA','INPUT','SELECT','OPTION','CODE','PRE','KBD','SAMP','VAR','SVG','MATH','CANVAS','IFRAME','AUDIO','VIDEO']);
const SKIP_ATTR='[contenteditable]:not([contenteditable="false"]),[translate="no"],.notranslate,#__madify_tr_host__';
const ST={on:false,busy:false,tl:CFG.tl||'en',quick:CFG.quick!==false,dark:!!CFG.dark,gen:0,rid:0,pending:new Map(),cache:new Map(),orig:new WeakMap(),nodes:new Set(),origTitle:null,obs:null,obsTimer:0,inflight:0,lastSel:'',lastRect:null,selTimer:0,toastTimer:0,btn:null,card:null,toast:null,host:null,shadow:null};
const post=m=>{try{window.chrome.webview.postMessage(m)}catch(e){}};
const sendState=()=>post({__madify_tr:true,kind:'state',on:ST.on,busy:ST.busy});
const langLabel=c=>{const h=LANGS.find(l=>l.c.toLowerCase()===(c||'').toLowerCase());return h?h.n:(c||'').toUpperCase();};
const shortCode=c=>(c||'').split('-')[0].toUpperCase()||'?';
function ensureUI(){
  if(ST.shadow)return ST.shadow;
  const host=document.createElement('div');
  host.id='__madify_tr_host__';
  host.style.cssText='all:initial;position:fixed;z-index:2147483647;top:0;left:0;width:0;height:0;pointer-events:none;';
  const shadow=host.attachShadow({mode:'closed'});
  // Bukan elemen <style>: situs dengan CSP ketat memblokirnya.
  const style=new CSSStyleSheet();
  style.replaceSync(`
    :host{all:initial;font-family:"Segoe UI",system-ui,-apple-system,sans-serif;}
    .wrap{font-family:"Segoe UI",system-ui,sans-serif;--bg:#1f1e24;--fg:#f4f2f7;--dim:#a8a4b2;--bd:rgba(255,255,255,.14);--hd:#2a2831;--ac:#ff7a2f;--hv:rgba(255,255,255,.1);--sh:0 12px 32px rgba(0,0,0,.48);}
    .wrap.light{--bg:#ffffff;--fg:#1f1d24;--dim:#605c6b;--bd:rgba(20,18,28,.14);--hd:#f3f1f6;--ac:#e02a55;--hv:rgba(20,18,28,.07);--sh:0 10px 28px rgba(20,18,28,.18);}
    .btn{position:fixed;pointer-events:auto;width:30px;height:30px;border-radius:10px;border:1px solid var(--bd);background:var(--bg);color:var(--ac);box-shadow:var(--sh);display:none;align-items:center;justify-content:center;cursor:pointer;padding:0;transition:transform .12s ease;}
    .btn:hover{transform:scale(1.08);background:var(--hd);}
    .card{position:fixed;pointer-events:auto;width:320px;max-width:calc(100vw - 16px);max-height:min(360px,calc(100vh - 16px));border-radius:14px;border:1px solid var(--bd);background:var(--bg);color:var(--fg);box-shadow:var(--sh);display:none;flex-direction:column;overflow:hidden;font-size:13px;line-height:1.45;}
    .head{display:flex;align-items:center;gap:6px;padding:7px 9px;background:var(--hd);border-bottom:1px solid var(--bd);}
    .pair{font-size:11px;font-weight:600;color:var(--dim);white-space:nowrap;letter-spacing:.3px;}
    .sel{margin-left:auto;background:var(--bg);color:var(--fg);border:1px solid var(--bd);border-radius:7px;font-size:11px;padding:2px 5px;outline:none;cursor:pointer;max-width:110px;}
    .ib{width:24px;height:24px;border-radius:7px;border:0;background:transparent;color:var(--dim);display:inline-flex;align-items:center;justify-content:center;cursor:pointer;padding:0;flex:none;}
    .ib:hover{background:var(--hv);color:var(--fg);}
    .body{padding:11px 13px;overflow:auto;user-select:text;}
    .main{font-size:14px;font-weight:500;color:var(--fg);white-space:pre-wrap;word-break:break-word;}
    .ipa{margin-top:4px;font-size:12px;color:var(--ac);font-family:"Segoe UI",sans-serif;}
    .dict{margin-top:9px;padding-top:8px;border-top:1px solid var(--bd);display:flex;flex-direction:column;gap:5px;}
    .pos{font-size:11px;font-weight:700;color:var(--dim);text-transform:lowercase;margin-right:5px;}
    .terms{font-size:12px;color:var(--fg);}
    .err{color:#ff5b6e;font-size:12px;}
    .muted{color:var(--dim);font-size:12px;}
    .toast{position:fixed;pointer-events:auto;top:14px;right:14px;display:none;align-items:center;gap:8px;padding:7px 12px;border-radius:10px;border:1px solid var(--bd);background:var(--bg);color:var(--fg);box-shadow:var(--sh);font-size:12px;}
    .toast.err{color:#ff5b6e;}
  `);
  shadow.adoptedStyleSheets=[style];
  const wrap=document.createElement('div');
  wrap.className=ST.dark?'wrap':'wrap light';
  const btn=document.createElement('button');
  btn.className='btn';
  btn.type='button';
  btn.setAttribute('aria-label','Translate');
  btn.append(TR_ICON());
  const card=document.createElement('div');
  card.className='card';
  const toast=document.createElement('div');
  toast.className='toast';
  wrap.append(btn,card,toast);
  shadow.append(wrap);
  (document.documentElement||document.body).appendChild(host);
  const stop=e=>{e.stopPropagation();};
  btn.addEventListener('mousedown',stop);
  btn.addEventListener('mouseup',stop);
  card.addEventListener('mousedown',stop);
  card.addEventListener('mouseup',stop);
  btn.addEventListener('click',e=>{e.stopPropagation();e.preventDefault();openQuick(ST.lastSel,ST.lastRect,ST.tl,true);});
  ST.host=host;ST.shadow=shadow;ST.wrap=wrap;ST.btn=btn;ST.card=card;ST.toast=toast;
  return shadow;
}
function applyTheme(){if(ST.wrap)ST.wrap.className=ST.dark?'wrap':'wrap light';}
function showToast(msg,isErr,ms){
  ensureUI();
  clearTimeout(ST.toastTimer);
  ST.toast.className=isErr?'toast err':'toast';
  ST.toast.textContent=msg;
  ST.toast.style.display='flex';
  if(ms>0)ST.toastTimer=setTimeout(()=>{ST.toast.style.display='none';},ms);
}
function hideToast(){if(ST.toast)ST.toast.style.display='none';clearTimeout(ST.toastTimer);}
function hideBtn(){if(ST.btn)ST.btn.style.display='none';}
function hideQuick(){hideBtn();if(ST.card)ST.card.style.display='none';}
function clampPos(x,y,w,h){
  const vw=window.innerWidth,vh=window.innerHeight;
  return [Math.max(8,Math.min(x,vw-w-8)),Math.max(8,Math.min(y,vh-h-8))];
}
function request(kind,payload){
  return new Promise((resolve,reject)=>{
    const rid=++ST.rid;
    ST.pending.set(rid,{resolve,reject,gen:ST.gen});
    post(Object.assign({__madify_tr:true,kind,rid,gen:ST.gen},payload));
  });
}
function speak(text,lang){
  try{
    if(!window.speechSynthesis||!text)return;
    speechSynthesis.cancel();
    const u=new SpeechSynthesisUtterance(text);
    if(lang)u.lang=lang;
    speechSynthesis.speak(u);
  }catch(e){}
}
function copyText(text,btn){
  const ok=()=>{btn.replaceChildren(OK_ICON());setTimeout(()=>btn.replaceChildren(COPY_ICON()),1100);};
  if(navigator.clipboard&&navigator.clipboard.writeText){
    navigator.clipboard.writeText(text).then(ok).catch(()=>fallbackCopy(text,ok));
  }else{fallbackCopy(text,ok);}
}
function fallbackCopy(text,done){
  try{const ta=document.createElement('textarea');ta.value=text;ta.style.cssText='position:fixed;opacity:0;';document.body.appendChild(ta);ta.select();document.execCommand('copy');ta.remove();done();}catch(e){}
}
const svg=(size,...parts)=>{const N='http://www.w3.org/2000/svg',s=document.createElementNS(N,'svg');
  for(const [k,v] of Object.entries({width:size,height:size,viewBox:'0 0 24 24',fill:'none',stroke:'currentColor','stroke-width':2,'stroke-linecap':'round','stroke-linejoin':'round'}))s.setAttribute(k,v);
  for(const d of parts){const p=document.createElementNS(N,'path');p.setAttribute('d',d);s.appendChild(p);}
  return s;};
const TR_ICON=()=>svg(16,'m5 8 6 6','m4 14 6-6 2-3','M2 5h12','M7 2h1','m22 22-5-10-5 10','M14 18h6');
const SPK_ICON=()=>svg(14,'M11 5 6 9H2v6h4l5 4z','M15.54 8.46a5 5 0 0 1 0 7.07');
const COPY_ICON=()=>svg(14,'M11 9h9a2 2 0 0 1 2 2v9a2 2 0 0 1-2 2h-9a2 2 0 0 1-2-2v-9a2 2 0 0 1 2-2z','M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1');
const OK_ICON=()=>svg(14,'M20 6 9 17l-5-5');
const X_ICON=()=>svg(14,'M18 6 6 18','M6 6l12 12');
function placeCard(r){
  const w=Math.min(320,window.innerWidth-16);
  const h=ST.card.offsetHeight||120;
  let x=r?r.left:16;
  let y=r?(r.bottom+8):16;
  if(y+h>window.innerHeight-8&&r&&r.top>h+16)y=r.top-h-8;
  const [cx,cy]=clampPos(x,y,w,Math.min(h,360));
  ST.card.style.left=cx+'px';
  ST.card.style.top=cy+'px';
}
function renderCardHeader(pairText,tl,onSpeak,onCopy){
  const head=document.createElement('div');
  head.className='head';
  const pair=document.createElement('span');
  pair.className='pair';
  pair.textContent=pairText;
  const sel=document.createElement('select');
  sel.className='sel';
  for(const l of LANGS){
    const o=document.createElement('option');
    o.value=l.c;o.textContent=l.n;
    if(l.c.toLowerCase()===(tl||'').toLowerCase())o.selected=true;
    sel.appendChild(o);
  }
  sel.addEventListener('change',()=>openQuick(ST.lastSel,ST.lastRect,sel.value,false));
  const spk=document.createElement('button');
  spk.className='ib';spk.type='button';spk.title=CFG.listen;spk.append(SPK_ICON());
  spk.disabled=!onSpeak;
  if(onSpeak)spk.addEventListener('click',onSpeak);
  const cp=document.createElement('button');
  cp.className='ib';cp.type='button';cp.title=CFG.copy;cp.append(COPY_ICON());
  cp.disabled=!onCopy;
  if(onCopy)cp.addEventListener('click',()=>onCopy(cp));
  const cls=document.createElement('button');
  cls.className='ib';cls.type='button';cls.title=CFG.close;cls.append(X_ICON());
  cls.addEventListener('click',hideQuick);
  head.append(pair,sel,spk,cp,cls);
  return head;
}
function openQuick(text,rect,tl,autoFlip){
  if(!text)return;
  ensureUI();
  hideBtn();
  const reqToken=++ST.rid;
  ST.card.replaceChildren();
  const body=document.createElement('div');
  body.className='body';
  const m=document.createElement('div');m.className='muted';m.textContent='…';
  body.appendChild(m);
  ST.card.append(renderCardHeader('AUTO → '+shortCode(tl),tl,null,null),body);
  ST.card.style.display='flex';
  placeCard(rect);
  ST.pending.set(reqToken,{
    gen:ST.gen,
    resolve:msg=>{
      if(ST.card.style.display==='none')return;
      ST.card.replaceChildren();
      const r=msg.res;
      const b=document.createElement('div');b.className='body';
      const main=document.createElement('div');main.className='main';main.dir='auto';main.textContent=r.text;
      b.appendChild(main);
      if(r.phonetic){
        const ipa=document.createElement('div');ipa.className='ipa';ipa.textContent='/'+r.phonetic+'/';
        b.appendChild(ipa);
      }
      if(r.dict&&r.dict.length){
        const dbox=document.createElement('div');dbox.className='dict';
        for(const e of r.dict){
          const row=document.createElement('div');
          const pos=document.createElement('span');pos.className='pos';pos.textContent=e.pos;
          const terms=document.createElement('span');terms.className='terms';terms.textContent=e.terms.join(', ');
          row.append(pos,terms);
          dbox.appendChild(row);
        }
        b.appendChild(dbox);
      }
      const pair=shortCode(r.src)+' → '+shortCode(r.tl);
      ST.card.append(renderCardHeader(pair,r.tl,()=>speak(text,r.src),cp=>copyText(r.text,cp)),b);
      placeCard(rect);
    },
    reject:err=>{
      if(ST.card.style.display==='none')return;
      ST.card.replaceChildren();
      const b=document.createElement('div');b.className='body';
      const e=document.createElement('div');e.className='err';e.textContent=CFG.fail;
      b.appendChild(e);
      ST.card.append(renderCardHeader('! → '+shortCode(tl),tl,null,null),b);
      placeCard(rect);
    }
  });
  post({__madify_tr:true,kind:'quick',rid:reqToken,gen:ST.gen,text,tl,auto:!!autoFlip});
}
function isEditable(el){
  if(!el)return false;
  if(el.nodeType===3)el=el.parentElement;
  if(!el||!el.tagName)return false;
  const tag=el.tagName;
  return tag==='INPUT'||tag==='TEXTAREA'||tag==='SELECT'||el.isContentEditable||!!(el.closest&&el.closest('[contenteditable]:not([contenteditable="false"])'));
}
function checkSelection(ev){
  if(!ST.quick)return;
  if(ev&&ST.host&&ev.composedPath&&ev.composedPath().includes(ST.host))return;
  clearTimeout(ST.selTimer);
  ST.selTimer=setTimeout(()=>{
    const sel=window.getSelection&&window.getSelection();
    if(!sel||sel.rangeCount===0||sel.isCollapsed){hideBtn();return;}
    const node=sel.anchorNode||sel.focusNode;
    if(isEditable(node)||isEditable(document.activeElement)){hideBtn();return;}
    const text=(sel.toString()||'').trim();
    if(!text||text.length>1200||!/\p{L}/u.test(text)){hideBtn();return;}
    const r=sel.getRangeAt(0).getBoundingClientRect();
    if(r.width===0&&r.height===0){hideBtn();return;}
    ensureUI();
    ST.lastSel=text;ST.lastRect=r;
    const [bx,by]=clampPos(r.right+4,r.bottom+6,30,30);
    ST.btn.style.left=bx+'px';
    ST.btn.style.top=by+'px';
    ST.btn.style.display='flex';
  },12);
}
function shouldSkipNode(n){
  if(!n||!n.parentElement)return true;
  const p=n.parentElement;
  if(SKIP_TAG.has(p.tagName))return true;
  if(p.closest&&p.closest(SKIP_ATTR))return true;
  const raw=ST.orig.has(n)?ST.orig.get(n):n.nodeValue;
  if(!raw)return true;
  const t=raw.trim();
  if(!t||!/\p{L}/u.test(t))return true;
  return false;
}
function collectNodes(root){
  if(!root)return [];
  const vis=[],rest=[];
  const vh=window.innerHeight||900;
  const walker=document.createTreeWalker(root,NodeFilter.SHOW_TEXT);
  let n;
  while((n=walker.nextNode())){
    if(shouldSkipNode(n))continue;
    const r=n.parentElement.getBoundingClientRect();
    if(r.bottom>=0&&r.top<=vh&&r.width>0&&r.height>0)vis.push(n);else rest.push(n);
  }
  return vis.concat(rest);
}
function stopObserver(){if(ST.obs){ST.obs.disconnect();ST.obs=null;}clearTimeout(ST.obsTimer);}
function startObserver(){
  stopObserver();
  if(!document.body||typeof MutationObserver==='undefined')return;
  const dirty=new Set();
  ST.obs=new MutationObserver(muts=>{
    if(!ST.on)return;
    for(const m of muts){
      if(m.type==='characterData'){
        if(!ST.orig.has(m.target))dirty.add(m.target);
      }else{
        for(const n of m.addedNodes){
          if(n.id==='__madify_tr_host__')continue;
          dirty.add(n);
        }
      }
    }
    if(!dirty.size)return;
    clearTimeout(ST.obsTimer);
    ST.obsTimer=setTimeout(()=>{
      const nodes=[];
      for(const d of dirty){
        if(d.nodeType===3){if(!shouldSkipNode(d))nodes.push(d);}
        else if(d.nodeType===1&&d.isConnected){nodes.push(...collectNodes(d));}
      }
      dirty.clear();
      if(nodes.length&&ST.on)runNodes(nodes,ST.gen,ST.tl,false);
    },350);
  });
  ST.obs.observe(document.body,{childList:true,subtree:true,characterData:false});
}
async function runNodes(nodes,gen,tl,withTitle){
  const byText=new Map();
  if(withTitle){
    if(ST.origTitle===null)ST.origTitle=document.title;
    const tt=ST.origTitle.trim();
    if(tt&&/\p{L}/u.test(tt)){
      const ck=tl+'\0'+tt;
      if(ST.cache.has(ck)){document.title=ST.cache.get(ck);}
      else{byText.set(tt,[{title:true}]);}
    }
  }
  for(const n of nodes){
    if(!n.isConnected)continue;
    if(!ST.orig.has(n))ST.orig.set(n,n.nodeValue);
    ST.nodes.add(n);
    const orig=ST.orig.get(n);
    const ck=tl+'\0'+orig;
    if(ST.cache.has(ck)){n.nodeValue=ST.cache.get(ck);continue;}
    let list=byText.get(orig);
    if(!list){list=[];byText.set(orig,list);}
    list.push(n);
  }
  const unique=Array.from(byText.keys());
  if(!unique.length)return;
  ST.inflight++;
  ST.busy=true;
  sendState();
  showToast('… '+langLabel(tl),false,0);
  try{
    for(let i=0;i<unique.length;i+=32){
      if(gen!==ST.gen||!ST.on)return;
      const slice=unique.slice(i,i+32);
      const msg=await request('batch',{tl,texts:slice});
      if(gen!==ST.gen||!ST.on)return;
      const items=msg.items||[];
      for(let j=0;j<slice.length;j++){
        const orig=slice[j];
        const tr=items[j];
        if(typeof tr!=='string')continue;
        ST.cache.set(tl+'\0'+orig,tr);
        const targets=byText.get(orig)||[];
        for(const t of targets){
          if(t.title){document.title=tr;}
          else if(t.isConnected){t.nodeValue=tr;}
        }
      }
    }
    if(gen===ST.gen&&ST.inflight<=1)hideToast();
  }catch(err){
    if(gen===ST.gen)showToast(CFG.fail,true,4000);
  }finally{
    ST.inflight=Math.max(0,ST.inflight-1);
    if(gen===ST.gen&&ST.inflight===0){ST.busy=false;sendState();}
  }
}
function translatePage(tl){
  if(!document.body)return;
  ST.tl=tl||ST.tl;
  ST.on=true;
  ST.gen++;
  ST.inflight=0;
  sendState();
  const nodes=collectNodes(document.body);
  runNodes(nodes,ST.gen,ST.tl,true);
  startObserver();
}
function restorePage(){
  ST.on=false;
  ST.busy=false;
  ST.gen++;
  ST.inflight=0;
  stopObserver();
  hideToast();
  for(const n of ST.nodes){
    if(n.isConnected&&ST.orig.has(n))n.nodeValue=ST.orig.get(n);
  }
  ST.nodes.clear();
  if(ST.origTitle!==null){document.title=ST.origTitle;}
  for(const [rid,p] of ST.pending){if(p.gen!==ST.gen)ST.pending.delete(rid);}
  sendState();
}
window.chrome.webview.addEventListener('message',ev=>{
  const m=ev.data;
  if(!m||!m.__madify_tr)return;
  if(m.cmd==='translate'){translatePage(m.tl);return;}
  if(m.cmd==='restore'){restorePage();return;}
  if(m.cmd==='config'){
    if(m.tl)ST.tl=m.tl;
    if(typeof m.quick==='boolean'){ST.quick=m.quick;if(!ST.quick)hideQuick();}
    if(typeof m.dark==='boolean'){ST.dark=m.dark;applyTheme();}
    return;
  }
  const p=ST.pending.get(m.rid);
  if(!p)return;
  ST.pending.delete(m.rid);
  if(m.err)p.reject(m.err);else p.resolve(m);
});
window.addEventListener('pageshow',e=>{if(e.persisted)sendState();});
document.addEventListener('mouseup',checkSelection,true);
document.addEventListener('dblclick',checkSelection,true);
document.addEventListener('mousedown',e=>{
  if(ST.host&&e.composedPath&&e.composedPath().includes(ST.host))return;
  hideQuick();
},true);
document.addEventListener('keydown',e=>{if(e.key==='Escape')hideQuick();},true);
}catch(e){}
})()"###;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_and_encoding() {
        assert_eq!(valid_target("vi"), "vi");
        assert_eq!(valid_target("ZH-cn"), "zh-CN");
        assert_eq!(valid_target("ar"), "ar");
        assert_eq!(valid_target("unknown"), valid_target(""));
        assert_eq!(form_encode("a b&é"), "a%20b%26%C3%A9");
    }

    #[test]
    fn chunks_respect_limits() {
        let items: Vec<String> = (0..10).map(|i| format!("item{i}")).collect();
        assert_eq!(chunk_indices(&items, 4, 1000), vec![(0, 4), (4, 8), (8, 10)]);
        let long = vec!["a".repeat(50), "b".repeat(50), "c".repeat(10)];
        assert_eq!(chunk_indices(&long, 32, 60), vec![(0, 1), (1, 2), (2, 3)]);
    }

    #[test]
    fn parses_batch_variants() {
        let nested = br#"[["Xin ch\u00e0o","en"],["Tr\u00ecnh duy\u1ec7t","en"]]"#;
        assert_eq!(parse_batch(nested, 2).unwrap(), (vec!["Xin chào".into(), "Trình duyệt".into()], "en".into()));
        let flat = br#"["Hello","World"]"#;
        assert_eq!(parse_batch(flat, 2).unwrap(), (vec!["Hello".into(), "World".into()], String::new()));
        assert!(parse_batch(flat, 3).is_err());
    }

    #[test]
    fn parses_quick_dictionary_payload() {
        let sample = r#"[[["nhẹ","lightweight",null,null,3],[null,null,null,"ˈlītˌwāt"]],[["adjective",["nhẹ cân","gọn"],[],"light-weight",3]],"en"]"#;
        let res = parse_quick(sample.as_bytes(), "vi").unwrap();
        assert_eq!(res.text, "nhẹ");
        assert_eq!(res.src, "en");
        assert_eq!(res.tl, "vi");
        assert_eq!(res.phonetic, "ˈlītˌwāt");
        assert_eq!(res.dict, vec![DictEntry { pos: "adjective".into(), terms: vec!["nhẹ cân".into(), "gọn".into()] }]);
    }

    #[test]
    fn ignores_unrelated_messages() {
        assert!(handle_req(r#"{"foo":"bar"}"#).is_none());
        assert!(handle_req("not json").is_none());
    }

    #[test]
    fn init_js_embeds_config() {
        let js = init_js("vi", true, false);
        assert!(!js.contains("__MADIFY_TR_CFG__"));
        assert!(js.contains("\"tl\":\"vi\""));
        assert!(js.contains("\"quick\":true"));
        assert!(js.contains("\"dark\":false"));
    }
}
