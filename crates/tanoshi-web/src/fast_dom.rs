//! Fast DOM batch helpers for high-count collections (reader pages, manga
//! chapters, cover grids, feeds, download queue, filters, and source lists).
//!
//! Uses `\0`-delimited packed string buffers, template `cloneNode(true)`,
//! `DocumentFragment` batching, and event delegation to minimize WASM<->JS
//! crossings and keep both runtime latency and bundle size low.

use wasm_bindgen::prelude::*;
use web_sys::Element;

/// Appends `s` to a `\0`-delimited buffer, stripping any embedded `\0` bytes so
/// untrusted source text can never shift subsequent fields.
#[inline]
pub fn push_packed(out: &mut String, s: &str) {
    if s.contains('\0') {
        for part in s.split('\0') {
            out.push_str(part);
        }
    } else {
        out.push_str(s);
    }
}

/// Packs an iterator of `&str` into a `\0`-delimited `String` for single-call
/// transfer to JS.
pub fn pack_strs<'a>(cap_hint: usize, iter: impl Iterator<Item = &'a str>) -> String {
    let mut out = String::with_capacity(cap_hint);
    let mut first = true;
    for s in iter {
        if !first {
            out.push('\0');
        }
        first = false;
        push_packed(&mut out, s);
    }
    out
}

#[wasm_bindgen(inline_js = r#"
const N="http://www.w3.org/2000/svg",D=document,E=(t,c,s)=>{const e=D.createElement(t);if(c)e.className=c;if(s)e.style.cssText=s;return e},
S=(v,f,k,c,ps)=>{const s=D.createElementNS(N,"svg");s.setAttribute("viewBox",v);s.setAttribute("fill",f);if(k)s.setAttribute("stroke",k);if(c)s.setAttribute("class",c);for(const p of ps){const e=D.createElementNS(N,"path");for(const x in p)e.setAttribute(x,p[x]);s.appendChild(e)}return s};

let caT,cbT,bdT;
export function covers_create(packed,unreads,favs,isBtn){
  if(!caT){
    const mk=t=>{const e=E(t,"manga-cover");if(t==="button")e.type="button";const i=E("img");i.alt="";i.loading="lazy";i.decoding="async";const d=E("div","title");d.appendChild(E("span"));e.append(i,d);return e};
    caT=mk("a");cbT=mk("button");bdT=E("div","unread-badge");bdT.appendChild(E("span"));
  }
  const tpl=isBtn?cbT:caT,p=packed?packed.split("\0"):[],n=unreads.length,out=new Array(n);
  for(let i=0,j=0;i<n;i++,j+=3){
    const e=tpl.cloneNode(true);
    if(!isBtn)e.setAttribute("href",p[j]);
    if(favs[i])e.className="manga-cover favorite";
    e.firstChild.setAttribute("src",p[j+1]);
    e.lastChild.firstChild.textContent=p[j+2];
    const u=unreads[i];
    if(u>0){const b=bdT.cloneNode(true);b.firstChild.textContent=String(u);e.insertBefore(b,e.lastChild)}
    e._idx=i;out[i]=e;
  }
  return out;
}
export function covers_replace(g,ns,idx){const f=D.createDocumentFragment();for(let i=0;i<idx.length;i++)f.appendChild(ns[idx[i]]);g.replaceChildren(f)}
export function covers_append(g,ns,off){const f=D.createDocumentFragment();for(let i=0;i<ns.length;i++){if(off)ns[i]._idx=off+i;f.appendChild(ns[i])}g.appendChild(f)}

let chT,chCbT,chDlT;
function chInit(){
  if(chT)return;
  const li=E("li","list-item ch-unread"),o=E("div",0,"display:inline-flex;padding:0.5rem;width:100%;"),
    r=E("div",0,"display:flex;justify-content:space-between;align-items:center;width:100%;"),
    c=E("div",0,"display:flex;flex-direction:column;"),t=E("span",0,"font-weight:500;margin-bottom:0.5rem;"),
    m=E("div",0,"margin-bottom:0.5rem;"),d=E("span",0,"font-size:smaller;font-weight:400;margin-right:0.5rem;"),
    sc=E("span",0,"font-size:small;font-weight:400;margin-right:0.5rem;");
  m.append(d,sc);c.append(t,m);r.appendChild(c);o.appendChild(r);li.appendChild(o);chT=li;
  const cb=E("input",0,"height:0.75rem;width:0.75rem;margin-left:0.5rem;margin-right:0.5rem;margin-top:auto;margin-bottom:auto;pointer-events:none;");
  cb.type="checkbox";cb.tabIndex=-1;chCbT=cb;
  const dl=E("div",0,"align-self:center;padding:0.25rem;");
  dl.appendChild(S("0 0 20 20","currentColor",0,"icon",[{"fill-rule":"evenodd","clip-rule":"evenodd",d:"M10 18a8 8 0 100-16 8 8 0 000 16zm3.707-9.293a1 1 0 00-1.414-1.414L9 10.586 7.707 9.293a1 1 0 00-1.414 1.414l2 2a1 1 0 001.414 0l4-4z"}]));
  chDlT=dl;
}
function chStat(li,o,c,pg,fl){
  if(fl&1){li.className="list-item ch-read";o.style.opacity="0.5"}
  else{li.className="list-item ch-unread";o.style.opacity=(fl&2)?"1":""}
  let p=li._pg;
  if(pg>=0){if(!p){p=E("span",0,"font-size:smaller;font-weight:400;");c.appendChild(p);li._pg=p}p.textContent="Page: "+(pg+1)}
  else if(p){p.remove();li._pg=null}
  const w=(fl&4)!==0;
  if(w&&!li._dl){const dl=chDlT.cloneNode(true);li.appendChild(dl);li._dl=dl}
  else if(!w&&li._dl){li._dl.remove();li._dl=null}
  let r=li._rm;
  if(fl&8){
    if(!r){r=E("span",0,"font-size:smaller;font-weight:500;");c.appendChild(r);li._rm=r}
    r.textContent=w?"Removed from source":"No longer available";if(!w)o.style.opacity="0.5";
  }else if(r){r.remove();li._rm=null}
}
export function chapters_build(ul,packed,pages,flags,order,editing){
  chInit();
  const p=packed?packed.split("\0"):[],n=pages.length,ns=new Array(n);
  for(let i=0,j=0;i<n;i++,j+=3){
    const li=chT.cloneNode(true),o=li.firstChild,c=o.firstChild.firstChild,m=c.children[1];
    c.firstChild.textContent=p[j];m.firstChild.textContent=p[j+1];m.lastChild.textContent=p[j+2];
    li._idx=i;li._o=o;li._c=c;li._pg=null;li._dl=null;li._rm=null;li._cb=null;
    chStat(li,o,c,pages[i],flags[i]);
    if(editing){const cb=chCbT.cloneNode(false);li.insertBefore(cb,o);li._cb=cb}
    ns[i]=li;
  }
  const f=D.createDocumentFragment();
  for(let i=0;i<order.length;i++)f.appendChild(ns[order[i]]);
  ul.replaceChildren(f);
  return ns;
}
export function chapters_update(ns,packed,pages,flags){
  chInit();
  const p=packed?packed.split("\0"):[];
  for(let i=0,j=0;i<ns.length;i++,j+=3){
    const li=ns[i],c=li._c,m=c.children[1];
    if(c.firstChild.textContent!==p[j])c.firstChild.textContent=p[j];
    if(m.firstChild.textContent!==p[j+1])m.firstChild.textContent=p[j+1];
    if(m.lastChild.textContent!==p[j+2])m.lastChild.textContent=p[j+2];
    chStat(li,li._o,c,pages[i],flags[i]);
  }
}
export function chapters_edit_op(ns,op,arg,indices){
  // op 0: set editing off, 1: set editing on, 2: set single checked (arg=idx, indices[0]=val),
  // 3: set all checked (arg=0/1), 4: set indices checked (arg=0/1)
  if(op===1){chInit();for(let i=0;i<ns.length;i++){const li=ns[i];if(!li._cb){const cb=chCbT.cloneNode(false);li.insertBefore(cb,li._o);li._cb=cb}}}
  else if(op===0){for(let i=0;i<ns.length;i++){const li=ns[i];if(li._cb){li._cb.remove();li._cb=null}}}
  else if(op===2){const cb=ns[arg]?._cb;if(cb)cb.checked=indices[0]!==0}
  else if(op===3){const v=arg!==0;for(let i=0;i<ns.length;i++){const cb=ns[i]._cb;if(cb)cb.checked=v}}
  else if(op===4){const v=arg!==0;for(let i=0;i<indices.length;i++){const cb=ns[indices[i]]?._cb;if(cb)cb.checked=v}}
}

export function closest_idx(t,s){if(t&&!t.closest)t=t.parentElement;if(!t||!t.closest)return -1;const e=t.closest(s);return e&&e._idx!==undefined?e._idx:-1}
export function closest_attr(t,s,a){if(t&&!t.closest)t=t.parentElement;if(!t||!t.closest)return null;const e=t.closest(s);return e?e.getAttribute(a):null}

export function reader_mount(cont,sent,mode,count,css){
  const tpl=E("img",mode===0?"continuous-image-loading":0,css);tpl.decoding="async";
  const ns=new Array(count),f=D.createDocumentFragment(),withId=mode!==1;
  for(let i=0;i<count;i++){const im=tpl.cloneNode(false);if(withId)im.id=String(i);im._idx=i;ns[i]=im;f.appendChild(im)}
  if(mode===0)cont.insertBefore(f,sent);else cont.replaceChildren(f);
  return ns;
}
export function reader_clear(ns){for(let i=0;i<ns.length;i++)ns[i].remove()}
export function reader_style(ns,mode,margin,mw,of,w,h,fullIdx,fitH){
  if(mode===10){for(let i=0;i<ns.length;i++){const e=ns[i];if(e.tagName==="IMG"){const s=e.style;s.marginTop=margin;s.marginBottom=margin}}return}
  if(mode===0||mode===1){for(let i=0;i<ns.length;i++){const e=ns[i];if(e.tagName==="IMG"){const s=e.style;s.maxWidth=mw;s.objectFit=of;s.width=w;s.height=h}}return}
  const ew=fitH?"auto":"100%";
  for(let i=0;i<ns.length;i++){const e=ns[i],s=e.style;if(e.tagName==="IMG"){s.maxWidth=mw;s.objectFit=of;s.height=h;s.width=(i===fullIdx||fitH)?"initial":w}else{s.width=ew;s.height=h}}
}
export function reader_op(ns,op,idx,val){
  const e=ns[idx];if(!e)return;
  if(op===0){if(e.tagName==="IMG"&&!e.hasAttribute("src"))e.setAttribute("src",val)}
  else if(op===1){if(e.tagName==="IMG"){e.classList.remove("continuous-image-loading");e.style.aspectRatio=""}}
  else if(op===2){e.style.display=val}
  else if(op===3){if(e.tagName==="IMG")e.style.width=val}
  else if(op===4){if(e.tagName==="IMG")e.removeAttribute("src")}
}
export function reader_set_dims(ns,idx,w,h){
  for(let i=0;i<idx.length;i++){const e=ns[idx[i]];if(e&&e.tagName==="IMG"){e.classList.remove("continuous-image-loading");e.style.aspectRatio=w[i]+"/"+h[i]}}
}
export function reader_replace_error(ns,idx,mode,fitH,h,vis){
  const old=ns[idx];if(!old||!old.parentNode)return;
  const d=E("div"),b=E("button");d.id=String(idx);d._idx=idx;b.textContent="Retry";b._retryIdx=idx;
  if(mode===0){d.style.cssText="display:flex;height:calc(100vw * 1.59);";b.style.cssText="margin:auto;"}
  else if(mode===1){d.style.cssText=`height:100vh;width:100vw;display:${vis?"flex":"none"};`;b.style.cssText="margin:auto;z-index:20;"}
  else{d.style.cssText=`width:${fitH?"auto":"100%"};height:${h};display:${vis?"flex":"none"};`;b.style.cssText="margin:auto;z-index:20;"}
  d.appendChild(b);old.parentNode.replaceChild(d,old);ns[idx]=d;
}
export function reader_replace_img(ns,idx,css,withId,withLoad){
  const old=ns[idx];if(!old||!old.parentNode)return;
  const im=E("img",withLoad?"continuous-image-loading":0,css);im.decoding="async";
  if(withId)im.id=String(idx);im._idx=idx;old.parentNode.replaceChild(im,old);ns[idx]=im;
}
export function reader_img_dims(t){return t&&t.tagName==="IMG"?new Uint32Array([t.naturalWidth|0,t.naturalHeight|0]):null}
export function reader_event_idx(t,isRetry){
  if(!t)return -1;
  if(isRetry){if(!t.closest)t=t.parentElement;if(!t||!t.closest)return -1;const b=t.closest("button");return b&&b._retryIdx!==undefined?b._retryIdx:-1}
  return t._idx!==undefined?t._idx:-1;
}
export function reader_find_visible(ns,vh,hint){
  const n=ns.length;if(n===0)return new Uint32Array([0,0,0]);
  const top=i=>ns[i].getBoundingClientRect().top,midY=vh*0.5;
  let lo=0,hi=n;const h=Math.min(Math.max(hint|0,0),n-1);
  if(top(h)<=midY){
    lo=h+1;let step=1;
    while(lo<n){if(top(lo)<=midY){const nx=lo+step;if(nx>=n){lo=lo+1;break}if(top(nx)<=midY){lo=nx+1;step<<=1}else{hi=nx;lo=lo+1;break}}else{hi=lo;break}}
  }else{
    hi=h;let step=1;
    while(hi>0){const pr=Math.max(0,hi-step);if(top(pr)>midY){hi=pr;step<<=1}else{lo=pr+1;break}}
  }
  while(lo<hi){const m=(lo+hi)>>>1;if(top(m)<=midY)lo=m+1;else hi=m}
  const mid=lo>0?lo-1:0;let first=mid;while(first>0&&top(first)>0)first--;
  let last=mid;while(last+1<n&&top(last+1)<=vh)last++;
  return new Uint32Array([first,mid,last]);
}
export function reader_scroll_to(ns,pg){window.scrollTo(0,ns[pg]?.offsetTop||0)}

let fdT;
export function feed_append(ul,packed,mids){
  if(!fdT){
    const li=E("li","list-item"),a=E("a","update-item"),th=E("div","update-item-thumbnail"),im=E("img");
    im.decoding="async";th.appendChild(im);
    const det=E("div","update-item-detail");
    det.append(E("span","manga-title"),E("span","last-chapter"),E("span","date-updated"));
    a.append(th,det);
    const b=E("button",0,"padding:0.5rem;");
    b.appendChild(S("0 0 24 24","none","currentColor","icon",[{"stroke-linecap":"round","stroke-linejoin":"round","stroke-width":"2",d:"M13 16h-1v-4h-1m1-4h.01M21 12a9 9 0 11-18 0 9 9 0 0118 0z"}]));
    li.append(a,b);fdT=li;
  }
  const p=packed?packed.split("\0"):[],f=D.createDocumentFragment();
  for(let i=0,j=0;i<mids.length;i++,j+=5){
    const li=fdT.cloneNode(true),a=li.firstChild,det=a.lastChild;
    a.setAttribute("href",p[j]);a.firstChild.firstChild.setAttribute("src",p[j+1]);
    det.children[0].textContent=p[j+2];det.children[1].textContent=p[j+3];det.children[2].textContent=p[j+4];
    li.lastChild.dataset.manga=String(mids[i]);f.appendChild(li);
  }
  ul.appendChild(f);
}

let scT;
export function search_set_covers(cont,packed,count){
  if(!scT){
    const a=E("a",0,"margin:0.25rem;position:relative;"),im=E("img",0,"height:12rem;border-radius:0.375rem;");
    im.alt="";im.decoding="async";
    const d=E("div",0,"position:absolute;bottom:0px;left:0px;font-size:0.875rem;background-image:linear-gradient(to top,#000000aa,transparent);width:100%;color:#f7fafc;padding-bottom:0.25rem;padding-top:1.75rem;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;border-bottom-right-radius:0.375rem;border-bottom-left-radius:0.375rem;");
    d.appendChild(E("span",0,"margin:0.125rem;"));a.append(im,d);scT=a;
  }
  const p=packed?packed.split("\0"):[],f=D.createDocumentFragment();
  for(let i=0,j=0;i<count;i++,j+=3){
    const a=scT.cloneNode(true);a.setAttribute("href",p[j]);a.firstChild.setAttribute("src",p[j+1]);
    a.lastChild.firstChild.textContent=p[j+2];f.appendChild(a);
  }
  cont.replaceChildren(f);
}

let qT;
const pages=(dl,tot)=>tot>0?dl+"/"+tot:"Waiting";
export function queue_new_store(){return new Map()}
export function queue_set_progress(map,id,dl,tot){
  const r=map.get(id);if(!r)return false;
  if(r.dl!==dl||r.tot!==tot){r.cn.data=pages(dl,tot);r.bs.width=tot>0?(dl/tot*100)+"%":"0%";r.dl=dl;r.tot=tot}
  return true;
}
export function queue_move(ul,map,id,pos,dl,tot){
  const r=map.get(id);if(!r)return false;
  if(r.dl!==dl||r.tot!==tot){r.cn.data=pages(dl,tot);r.bs.width=tot>0?(dl/tot*100)+"%":"0%";r.dl=dl;r.tot=tot}
  if(ul.children[pos]!==r.li){r.li.remove();ul.insertBefore(r.li,ul.children[pos]||null)}
  return true;
}
export function queue_sync(ul,map,ids,packed,dls,tots,orderIds,fullSync){
  if(!qT){
    const li=E("li","list-item","display:flex;align-items:center;"),btns=E("div",0,"display:flex;flex-direction:column;align-items:center;");
    const rb="margin-top:0.175rem;margin-bottom:0.175rem;",mk=(id,st,d)=>{const b=E("button",0,st);b.id=id;b.appendChild(S("0 0 20 20","currentColor",0,"icon",[{"fill-rule":"evenodd","clip-rule":"evenodd",d}]));return b};
    btns.append(mk("move-up-btn",rb,"M14.707 12.707a1 1 0 01-1.414 0L10 9.414l-3.293 3.293a1 1 0 01-1.414-1.414l4-4a1 1 0 011.414 0l4 4a1 1 0 010 1.414z"),
      mk("remove-btn",rb+"color:red;","M4.293 4.293a1 1 0 011.414 0L10 8.586l4.293-4.293a1 1 0 111.414 1.414L11.414 10l4.293 4.293a1 1 0 01-1.414 1.414L10 11.414l-4.293 4.293a1 1 0 01-1.414-1.414L8.586 10 4.293 5.707a1 1 0 010-1.414z"),
      mk("move-down-btn",rb,"M5.293 7.293a1 1 0 011.414 0L10 10.586l3.293-3.293a1 1 0 111.414 1.414l-4 4a1 1 0 01-1.414 0l-4-4a1 1 0 010-1.414z"));
    const bd=E("div",0,"display:flex;flex-direction:column;width:100%;margin:0.25rem;"),
      r1=E("div",0,"display:flex;justify-content:space-between;width:100%;margin:0.25rem;"),
      r2=E("div",0,"display:flex;justify-content:space-between;width:100%;margin:0.25rem;"),
      mt=E("span",0,"font-weight:600;"),pr=E("span"),tr=E("div",0,"height:0.5rem;width:100%;margin:0.25rem;background-color:var(--primary-color-300);"),
      bar=E("div",0,"height:100%;background-color:var(--primary-color);width:0%;");
    pr.appendChild(D.createTextNode(""));r1.append(mt,E("span"));r2.append(E("span"),pr);tr.appendChild(bar);bd.append(r1,r2,tr);li.append(btns,bd);qT=li;
  }
  const p=packed?packed.split("\0"):[];
  for(let i=0,j=0;i<ids.length;i++,j+=4){
    const id=ids[i],dl=dls[i],tot=tots[i],pct=tot>0?(dl/tot*100)+"%":"0%";
    let r=map.get(id);
    if(!r){
      const li=qT.cloneNode(true),bd=li.lastChild,r1=bd.children[0],r2=bd.children[1],bar=bd.children[2].firstChild;
      li.dataset.cid=String(id);
      const cn=r2.children[1].firstChild;cn.data=pages(dl,tot);bar.style.width=pct;
      r={li,cn,bs:bar.style,dl,tot,ls:[r1.children[0],r1.children[1],r2.children[0]],lt:[]};map.set(id,r);
    }else if(r.dl!==dl||r.tot!==tot){r.cn.data=pages(dl,tot);r.bs.width=pct;r.dl=dl;r.tot=tot}
    for(let k=0;k<3;k++)if(r.lt[k]!==p[j+k])r.ls[k].textContent=r.lt[k]=p[j+k];
    const err=p[j+3];
    if(err&&!r.err){
      const b=E("button");b.id="retry-btn";b.textContent="Failed · Retry";
      r.err=E("div",0,"display:flex;flex-direction:column;align-items:center;overflow-wrap:anywhere;");
      r.err.append(E("span",0,"font-size:smaller;"),b);r.li.lastChild.appendChild(r.err);
    }else if(!err&&r.err){r.err.remove();r.err=null}
    if(err)r.err.firstChild.textContent=err;
  }
  if(!fullSync)return;
  const n=orderIds.length;
  if(map.size!==n){const k=new Set(orderIds);for(const[id,r]of map)if(!k.has(id)){r.li.remove();map.delete(id)}}
  if(ul.childElementCount===0){const f=D.createDocumentFragment();for(let i=0;i<n;i++)f.appendChild(map.get(orderIds[i]).li);ul.appendChild(f);return}
  if(ul.childElementCount===n){
    let fb=-1,cur=ul.firstElementChild;
    for(let i=0;i<n;i++,cur=cur.nextElementSibling)if(cur!==map.get(orderIds[i]).li){fb=i;break}
    if(fb===-1)return;
    ul.insertBefore(map.get(orderIds[fb]).li,ul.children[fb]);
    let ok=true;cur=ul.firstElementChild;
    for(let i=0;i<n;i++,cur=cur.nextElementSibling)if(cur!==map.get(orderIds[i]).li){ok=false;break}
    if(ok)return;
  }
  const f=D.createDocumentFragment();for(let i=0;i<n;i++)f.appendChild(map.get(orderIds[i]).li);ul.replaceChildren(f);
}

let siT,saT;
export function sources_render(ul,packed,hasUpd,inst,busy){
  if(!siT){
    const mk=a=>{const li=E("li","list-item"),w=E(a?"a":"div",0,"display:flex;width:100%;"),im=E("img",0,"width:2.5rem;height:2.5rem;margin-right:0.5rem;"),c=E("div",0,"display:flex;flex-direction:column;");im.decoding="async";c.append(E("span"),E("span"));w.append(im,c);li.appendChild(w);return li};
    siT=mk(1);saT=mk(0);
  }
  const tpl=inst?siT:saT,p=packed?packed.split("\0"):[],f=D.createDocumentFragment();
  for(let i=0,j=0;i<hasUpd.length;i++,j+=4){
    const li=tpl.cloneNode(true),w=li.firstChild,c=w.lastChild;
    if(inst)w.setAttribute("href","/settings/sources/"+p[j]);
    w.firstChild.setAttribute("src",p[j+3]);c.children[0].textContent=p[j+1];c.children[1].textContent=p[j+2];
    if(inst&&hasUpd[i]){const b=E("button");b.disabled=busy;b.dataset.sid=p[j];b.dataset.upd="1";b.textContent="Update";li.appendChild(b)}
    else if(!inst){const b=E("button");b.disabled=busy;b.dataset.sid=p[j];b.dataset.upd="0";b.textContent="Install";li.appendChild(b)}
    else li.appendChild(E("div"));
    f.appendChild(li);
  }
  ul.replaceChildren(f);
}
export function sources_set_busy(ul,busy){const bs=ul.querySelectorAll("button[data-sid]");for(let i=0;i<bs.length;i++)bs[i].disabled=busy}

let triT;
export function tristate_mount(cont,packed,states){
  if(!triT){
    const r=E("div",0,"margin-top:0.25rem;margin-bottom:0.25rem;display:flex;align-items:center;"),cb=E("input","tri-state","margin-top:0.25rem;margin-bottom:0.25rem;");
    cb.type="checkbox";r.append(cb,E("label"));triT=r;
  }
  const p=packed?packed.split("\0"):[],n=states.length,rs=new Array(n),f=D.createDocumentFragment();
  for(let i=0;i<n;i++){
    const r=triT.cloneNode(true),cb=r.firstChild,l=r.lastChild,st=states[i];
    r._idx=i;l.textContent=p[i];cb.checked=st===1;cb.indeterminate=st===0;
    if(st===2)l.style.textDecoration="line-through";rs[i]=r;f.appendChild(r);
  }
  cont.replaceChildren(f);return rs;
}
export function tristate_set(rs,idx,st){const r=rs[idx];if(!r)return;r.firstChild.checked=st===1;r.firstChild.indeterminate=st===0;r.lastChild.style.textDecoration=st===2?"line-through":""}
"#)]
extern "C" {
    pub fn covers_create(packed: &str, unreads: &[i32], favs: &[u8], is_btn: bool)
        -> js_sys::Array;
    pub fn covers_replace(grid: &Element, nodes: &js_sys::Array, indices: &[u32]);
    pub fn covers_append(grid: &Element, nodes: &js_sys::Array, offset: u32);

    pub fn chapters_build(
        ul: &Element,
        packed: &str,
        pages: &[i32],
        flags: &[u8],
        order: &[u32],
        editing: bool,
    ) -> js_sys::Array;
    pub fn chapters_update(nodes: &js_sys::Array, packed: &str, pages: &[i32], flags: &[u8]);
    pub fn chapters_edit_op(nodes: &js_sys::Array, op: u8, arg: u32, indices: &[u32]);

    pub fn closest_idx(target: &JsValue, selector: &str) -> i32;
    pub fn closest_attr(target: &JsValue, selector: &str, attr: &str) -> Option<String>;

    pub fn reader_mount(
        cont: &Element,
        sent: Option<&Element>,
        mode: u8,
        count: u32,
        css: &str,
    ) -> js_sys::Array;
    pub fn reader_clear(nodes: &js_sys::Array);
    pub fn reader_style(
        nodes: &js_sys::Array,
        mode: u8,
        margin: &str,
        mw: &str,
        of: &str,
        w: &str,
        h: &str,
        full_idx: i32,
        fit_h: bool,
    );
    pub fn reader_op(nodes: &js_sys::Array, op: u8, idx: u32, val: &str);
    pub fn reader_set_dims(nodes: &js_sys::Array, idx: &[u32], widths: &[u32], heights: &[u32]);
    pub fn reader_replace_error(
        nodes: &js_sys::Array,
        idx: u32,
        mode: u8,
        fit_h: bool,
        h: &str,
        vis: bool,
    );
    pub fn reader_replace_img(
        nodes: &js_sys::Array,
        idx: u32,
        css: &str,
        with_id: bool,
        with_load: bool,
    );
    pub fn reader_img_dims(target: &JsValue) -> JsValue;
    pub fn reader_event_idx(target: &JsValue, is_retry: bool) -> i32;
    pub fn reader_find_visible(
        nodes: &js_sys::Array,
        vh: f64,
        hint: u32,
    ) -> js_sys::Uint32Array;
    pub fn reader_scroll_to(nodes: &js_sys::Array, page: u32);

    pub fn feed_append(ul: &Element, packed: &str, manga_ids: &[f64]);
    pub fn search_set_covers(cont: &Element, packed: &str, count: u32);

    pub fn queue_new_store() -> js_sys::Map;
    pub fn queue_set_progress(map: &js_sys::Map, id: f64, dl: i32, tot: i32) -> bool;
    pub fn queue_move(
        ul: &Element,
        map: &js_sys::Map,
        id: f64,
        pos: u32,
        dl: i32,
        tot: i32,
    ) -> bool;
    pub fn queue_sync(
        ul: &Element,
        map: &js_sys::Map,
        ids: &[f64],
        packed: &str,
        dls: &[i32],
        tots: &[i32],
        order_ids: &[f64],
        full_sync: bool,
    );

    pub fn sources_render(
        ul: &Element,
        packed: &str,
        has_upd: &[u8],
        inst: bool,
        busy: bool,
    );
    pub fn sources_set_busy(ul: &Element, busy: bool);

    pub fn tristate_mount(cont: &Element, packed: &str, states: &[u8]) -> js_sys::Array;
    pub fn tristate_set(rows: &js_sys::Array, idx: u32, st: u8);
}

/// Handles a delegated click on an `<a href="...">` inside a fast-DOM container,
/// navigating via the Dioxus router on unmodified primary clicks.
pub fn handle_delegated_link_click(e: &dioxus::events::MouseEvent) {
    use dioxus::prelude::*;
    use dioxus::web::WebEventExt;
    use wasm_bindgen::JsCast;

    let raw = e.data().as_web_event();
    if let Some(me) = raw.dyn_ref::<web_sys::MouseEvent>() {
        if me.button() != 0 || me.meta_key() || me.ctrl_key() || me.shift_key() || me.alt_key() {
            return;
        }
        if let Some(target) = me.target()
            && let Some(href) = closest_attr(target.as_ref(), "a[href]", "href")
            && href.starts_with('/')
            && !href.starts_with("//")
        {
            me.prevent_default();
            navigator().push(href);
        }
    }
}
