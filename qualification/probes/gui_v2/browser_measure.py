"""Measured DOM geometry and text contrast, with coverage limits retained in every row."""

MEASURE = r"""() => {
 const rendered = el => {
   const s = getComputedStyle(el), r = el.getBoundingClientRect();
   for(let p=el.parentElement;p;p=p.parentElement) {
     if(p.tagName==='DETAILS'&&!p.open&&!p.querySelector(':scope > summary')?.contains(el)) return false;
   }
   return (!el.checkVisibility||el.checkVisibility({opacityProperty:true,visibilityProperty:true,contentVisibilityAuto:true}))&&
     !!el.getClientRects().length && s.visibility === 'visible' && ((r.width>0&&r.height>0)||(el.namespaceURI==='http://www.w3.org/2000/svg'&&s.stroke!=='none'&&parseFloat(s.strokeWidth)>0&&(r.width>0||r.height>0))) &&
     !el.closest('[hidden],.sr-only,.visually-hidden');
 };
 const shown = el => rendered(el)&&!el.closest('[aria-hidden=true]');
 const name = el => (el.getAttribute('aria-label') ||
   (el.getAttribute('aria-labelledby') || '').split(/\s+/).map(id => document.getElementById(id)?.textContent || '').join(' ') ||
   [...(el.labels||[])].map(x=>x.textContent).join(' ') || el.innerText || el.textContent || el.getAttribute('title') ||
   el.id || el.tagName).trim().replace(/\s+/g,' ').slice(0,160);
 const box = el => {
   const r=el.getBoundingClientRect();
   return [r.x,r.y,r.width,r.height].map(n=>Math.round(n*100)/100);
 };
 const colour = text => {
   const n=text.match(/[\d.]+/g)?.map(Number);
   return text.startsWith('rgb')&&n?.length>=3 ? [n[0],n[1],n[2],n[3]??1] : null;
 };
 const blend=(top,bottom)=>top.slice(0,3).map((v,i)=>v*top[3]+bottom[i]*(1-top[3]));
 const lum=c=>c.slice(0,3).map(v=>v/255).map(v=>v<=.04045?v/12.92:((v+.055)/1.055)**2.4)
   .reduce((a,v,i)=>a+v*[.2126,.7152,.0722][i],0);
 const background = (el, ignoreImages=false) => {
   const layers=[];
   for(let p=el;p;p=p.parentElement) {
     const s=getComputedStyle(p), c=colour(s.backgroundColor);
     if((!ignoreImages&&s.backgroundImage!=='none')||Number(s.opacity)!==1) return null;
     if(c?.[3]>0) layers.push(c);
     if(c?.[3]===1) break;
   }
   return layers.reverse().reduce((under,over)=>blend(over,under),[255,255,255]);
 };
 const textNodes=[...document.querySelectorAll('body *')].filter(el=>shown(el)&&
   !['STYLE','SCRIPT','OPTION','SVG'].includes(el.tagName)&&
   [...el.childNodes].some(n=>n.nodeType===3&&n.textContent.trim()));
 const contrastFailures=[], contrastSkipped=[];
 let contrastSamples=0;
 for(const el of textNodes) {
   if(el.closest(':disabled,[aria-disabled=true]')) continue;
   const s=getComputedStyle(el),fg=colour(el.namespaceURI==='http://www.w3.org/2000/svg'?s.fill:s.color),bg=background(el);
   if(!fg||!bg) { contrastSkipped.push({name:name(el),reason:'unresolved colour/image/opacity'}); continue; }
   contrastSamples++;
   const pair=[lum(blend(fg,bg)),lum(bg)].sort((a,b)=>a-b),ratio=(pair[1]+.05)/(pair[0]+.05);
   const fs=parseFloat(s.fontSize),min=fs>=24||(fs>=18.67&&Number(s.fontWeight)>=700)?3:4.5;
   if(ratio+.00001<min) contrastFailures.push({name:name(el),foreground:fg,background:bg,
     fontSize:fs,fontWeight:s.fontWeight,ratio:Math.round(ratio*1000)/1000,required:min,rect:box(el)});
 }
 const controls=[...document.querySelectorAll('button,a[href],input,select,textarea,summary,[role=button],[role=tab]')]
   .filter(shown).map(el=>({name:name(el),tag:el.tagName,rect:box(el),disabled:!!el.disabled,
     labelled:!!(el.getAttribute('aria-label')||el.getAttribute('aria-labelledby')||el.labels?.length||el.innerText?.trim())}));
 const topControls=[...document.querySelectorAll('.project-topbar button,.project-topbar input,.project-topbar select,.project-topbar summary')].filter(shown);
 const topbarOverlaps=[];
 for(let i=0;i<topControls.length;i++) for(let j=i+1;j<topControls.length;j++) {
   const a=topControls[i],b=topControls[j]; if(a.contains(b)||b.contains(a)) continue;
   const x=a.getBoundingClientRect(),y=b.getBoundingClientRect();
   if(Math.min(x.right,y.right)-Math.max(x.left,y.left)>1&&Math.min(x.bottom,y.bottom)-Math.max(x.top,y.top)>1)
     topbarOverlaps.push({first:name(a),second:name(b),firstRect:box(a),secondRect:box(b)});
 }
 const overflow=[...document.querySelectorAll('main button,main input,main textarea,main select,main section,main table,main pre')]
   .filter(shown).map(el=>({name:name(el),tag:el.tagName,rect:box(el)}))
   .filter(({rect:r})=>r[0]<-1||r[0]+r[2]>innerWidth+1);
 const graphicalSamples=[],graphicalSkipped=[];
 for(const el of [...document.querySelectorAll('svg path,svg line,svg rect,svg circle,svg polygon,svg polyline')].filter(rendered)) {
   const s=getComputedStyle(el),bg=background(el),base=background(el,true);
   for(const property of ['stroke','fill']) {
     const fg=colour(s[property]);
     if(fg) fg[3]*=Number(property==='fill'?s.fillOpacity:s.strokeOpacity);
     if(!fg||fg[3]===0||property==='stroke'&&parseFloat(s.strokeWidth)===0) continue;
     const group=el.closest('svg');
     const label=group?.getAttribute('aria-label')||group?.querySelector('title')?.textContent||group?.getAttribute('class')||el.tagName;
     if(!base) {graphicalSkipped.push({name:label,property,reason:'unresolved background/opacity'});continue;}
     const pair=[lum(blend(fg,base)),lum(base)].sort((a,b)=>a-b);
     graphicalSamples.push({name:label,property,foreground:fg,background:base,
       ratio:Math.round((pair[1]+.05)/(pair[0]+.05)*1000)/1000,required:3,
       backgroundImagePresent:!bg,decorative:!!el.closest('[aria-hidden=true]'),rect:box(el)});
   }
 }
 let focusIndicator=null;
 const focused=document.activeElement;
 if(focused&&focused!==document.body) {
   const s=getComputedStyle(focused),fg=colour(s.outlineColor),bg=background(focused.parentElement);
   const pair=fg&&bg?[lum(blend(fg,bg)),lum(bg)].sort((a,b)=>a-b):null;
   focusIndicator={name:name(focused),outlineStyle:s.outlineStyle,outlineWidth:s.outlineWidth,
     outlineColor:s.outlineColor,outlineOffset:s.outlineOffset,boxShadow:s.boxShadow,
     focusVisible:focused.matches(':focus-visible'),parentBackground:bg,
     outlineContrastAgainstParent:pair?Math.round((pair[1]+.05)/(pair[0]+.05)*1000)/1000:null,
     coverage:'Computed outline compared with the parent background. Shadow-only rings and image backgrounds require capture inspection.'};
 }
 return {innerWidth,scrollWidth:document.documentElement.scrollWidth,height:innerHeight,
   shellTheme:document.querySelector('.app-shell')?.getAttribute('data-theme'),
   observedUiScale:document.documentElement.getAttribute('data-ui-scale'),
   panel:document.querySelector('main > [role=tabpanel]:not([hidden]),[id^=space-panel-]:not([hidden])')?.id,
   headings:[...document.querySelectorAll('main h1,main h2,main h3')].filter(shown).map(name),
   alerts:[...document.querySelectorAll('[role=alert]')].filter(shown).map(name),
   controls,overflow,topbarOverlaps,contrastSamples,contrastSkipped,contrastFailures,
   svgPaintElements:document.querySelectorAll('svg path,svg line,svg rect,svg circle,svg polygon,svg polyline').length,
   graphicalSamples,graphicalSkipped,focusIndicator,
   focus:{name:document.activeElement?name(document.activeElement):null,tag:document.activeElement?.tagName},
   computedFonts:[...new Set(textNodes.map(el=>getComputedStyle(el).fontFamily))],
   coverage:'Rendered text with flat composited backgrounds, SVG paints against their base background, and computed keyboard focus outlines. Decorative classification, patterned backgrounds and shadow-only focus rings require capture inspection.'};
}"""


def measure(page):
    return page.evaluate(MEASURE)


# Keep precisely the same visibility, colour and background compositing helpers.
CONTRAST_TEXT = MEASURE.split(" const textNodes=", 1)[0].replace(
    "() => {", "({selector, minimum}) => {", 1) + r"""
 const roots=[...document.querySelectorAll(selector)];
 const samples=[],skipped=[];
 for(const root of roots) {
   const candidates=[root,...root.querySelectorAll('*')].filter(el=>
     [...el.childNodes].some(n=>n.nodeType===3&&n.textContent.trim()));
   for(const el of candidates) {
     if(!shown(el)) {skipped.push({name:name(el),reason:'not rendered',rect:box(el)});continue;}
     const s=getComputedStyle(el),fg=colour(el.namespaceURI==='http://www.w3.org/2000/svg'?s.fill:s.color),bg=background(el);
     if(!fg||!bg) {skipped.push({name:name(el),reason:'unresolved colour/image/opacity',rect:box(el)});continue;}
     const effective=blend(fg,bg),pair=[lum(effective),lum(bg)].sort((a,b)=>a-b);
     const ratio=(pair[1]+.05)/(pair[0]+.05);
     samples.push({name:name(el),tag:el.tagName,foreground:fg,effectiveForeground:effective,
       background:bg,fontSize:parseFloat(s.fontSize),fontWeight:s.fontWeight,
       ratio:Math.round(ratio*1000)/1000,required:minimum,passed:ratio+.00001>=minimum,
       rect:box(el),selectedRootRect:box(root)});
   }
 }
 return {selector,minimum,matched_elements:roots.length,samples,skipped,
   coverage:'Selected rendered text with the same flat-background compositing as measure; fixed caller threshold without a large-text exception. Unresolved image/ancestor-opacity cases remain skipped.'};
}"""


def contrast_text(page, selector, minimum=4.5):
    """Return every scoped text ratio, including passing samples and explicit skips."""
    if not isinstance(minimum, (int, float)) or not 1 <= minimum <= 21:
        raise ValueError("Contrast threshold must be between 1 and 21")
    return page.evaluate(CONTRAST_TEXT, {"selector": selector, "minimum": minimum})
