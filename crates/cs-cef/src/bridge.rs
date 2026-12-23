//! The scripts cellsurf runs in pages, and what they report. How they run
//! and answer is in [`crate::cdp`].

use cs_api::{HintKind, HintTarget, Rect};

/// JavaScript string literal for `s` (JSON-compatible escaping).
pub fn js_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Describe an object for the console: called on it, in the page's world.
pub const DESCRIBE: &str = r#"function(){
function fmt(v,d){try{
 if(v===undefined)return 'undefined'; if(v===null)return 'null';
 var t=typeof v;
 if(t==='string')return d?JSON.stringify(v):v;
 if(t==='function')return 'ƒ '+(v.name||'anonymous')+'()';
 if(t!=='object')return String(v);
 if(v instanceof Error)return v.name+': '+v.message;
 if(typeof Node!=='undefined'&&v instanceof Node)return '<'+(v.nodeName||'').toLowerCase()+(v.id?' id="'+v.id+'"':'')+'>';
 if(Array.isArray(v)){if(d>1)return '[…]';return '['+v.slice(0,50).map(function(x){return fmt(x,d+1)}).join(', ')+(v.length>50?', …':'')+']';}
 if(d>1)return '{…}';
 return '{'+Object.keys(v).slice(0,30).map(function(k){return k+': '+fmt(v[k],d+1)}).join(', ')+'}';
}catch(e){return String(v)}}
return fmt(this,0);
}"#;

/// Collect visible clickable elements (Vimium-style) in device pixels.
pub const HINTS: &str = r#"(function(){
var out=[],dpr=window.devicePixelRatio||1,vw=innerWidth,vh=innerHeight;
var sel='a[href],button,input:not([type=hidden]),select,textarea,summary,[onclick],[role=button],[role=link],[role=tab],[role=menuitem],[role=checkbox],[role=option],[tabindex]:not([tabindex="-1"]),[contenteditable=""],[contenteditable=true]';
var els=document.querySelectorAll(sel);
for(var i=0;i<els.length&&out.length<400;i++){var e=els[i];var rs=e.getClientRects();if(!rs.length)continue;var r=rs[0];
 if(r.width<2||r.height<2||r.bottom<=0||r.right<=0||r.top>=vh||r.left>=vw)continue;
 var st=getComputedStyle(e);if(st.visibility==='hidden'||st.display==='none'||parseFloat(st.opacity)===0)continue;
 var cx=Math.min(Math.max(r.left+Math.min(r.width,24)/2,0),vw-1),cy=Math.min(Math.max(r.top+r.height/2,0),vh-1);
 var top=document.elementFromPoint(cx,cy);if(top&&top!==e&&!e.contains(top)&&!top.contains(e))continue;
 var tag=e.tagName.toUpperCase();var kind=tag==='A'?'link':(tag==='INPUT'||tag==='TEXTAREA'||tag==='SELECT'||e.isContentEditable)?'input':'button';
 var txt=String(e.innerText||e.value||e.placeholder||e.title||e.getAttribute('aria-label')||'').replace(/\s+/g,' ').trim().slice(0,60).toWellFormed();
 var href=(e.href&&e.href.baseVal!==undefined)?new URL(e.href.baseVal,document.baseURI).href:String(e.href||'');
 out.push([Math.round(r.left*dpr),Math.round(r.top*dpr),Math.round(r.width*dpr),Math.round(r.height*dpr),kind,encodeURIComponent(href.toWellFormed()),encodeURIComponent(txt)].join(','));
}
return out.join(';');
})()"#;

/// Report what pages copy (Copy buttons, `copy` listeners): Chromium's own
/// clipboard is not the terminal's. Runs in the page's world, as it must see
/// the page's calls, before the page's scripts, which can't get at the token.
/// A report counts only just after the user did something (see `client.rs`),
/// and a page that copies in a loop is heard at most ten times a second.
pub fn copies(token: &str) -> String {
    COPIES.replacen("TOKEN", &js_string(token), 1)
}

const COPIES: &str = r#"(function(){
'use strict';
const mark=TOKEN,log=console.debug.bind(console),later=setTimeout.bind(window);
let quiet=true,next=null;
const say=()=>{if(next===null){quiet=true;return}log(mark+next);next=null;quiet=false;later(say,100)};
const tell=t=>{t=String(t);if(t&&t.length<=1048576){next=t;if(quiet)say()}};
const picked=()=>{const a=document.activeElement;
 if(a&&/^(INPUT|TEXTAREA)$/.test(a.tagName)&&a.type!=='password'){try{if(a.selectionEnd>a.selectionStart)return a.value.slice(a.selectionStart,a.selectionEnd)}catch{}}
 return getSelection().toString()};
for(const type of ['copy','cut'])addEventListener(type,e=>{if(e.isTrusted)tell(e.defaultPrevented?e.clipboardData.getData('text/plain'):picked())});
if(!window.Clipboard)return;
const {apply}=Reflect,then=Function.prototype.call.bind(Promise.prototype.then);
const wrap=(name,see)=>{const f=Clipboard.prototype[name];if(f)Clipboard.prototype[name]=new Proxy(f,{apply(f,self,args){const done=apply(f,self,args);then(done,()=>see(...args),()=>{});return done}})};
wrap('writeText',tell);
wrap('write',async items=>{for(const i of items)if(i.types.includes('text/plain'))return tell(await(await i.getType('text/plain')).text())});
})()"#;

pub(crate) fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hex = |c: u8| (c as char).to_digit(16);
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The targets in the result of [`HINTS`].
pub fn parse_hints(list: &str) -> Vec<HintTarget> {
    let mut v = Vec::new();
    for item in list.split(';') {
        let f: Vec<&str> = item.split(',').collect();
        if f.len() < 7 {
            continue;
        }
        let n = |i: usize| f[i].parse::<i32>().unwrap_or(0);
        let url = percent_decode(f[5]);
        v.push(HintTarget {
            rect: Rect::new(n(0), n(1), n(2), n(3)),
            kind: match f[4] {
                "link" => HintKind::Link,
                "input" => HintKind::Input,
                "button" => HintKind::Button,
                _ => HintKind::Other,
            },
            url: if url.is_empty() { None } else { Some(url) },
            text: percent_decode(f[6]),
        });
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parse_messages() {
        let v =
            parse_hints("10,20,30,40,link,https%3A%2F%2Fa.b%2Fc,Hello%20world;1,2,3,4,input,,;1,2");
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].url.as_deref(), Some("https://a.b/c"));
        assert_eq!(v[0].text, "Hello world");
        assert_eq!(v[1].kind, HintKind::Input);
        assert_eq!(parse_hints(""), vec![]);
        assert_eq!(percent_decode("%é%4a%4"), "%éJ%4");
        assert_eq!(js_string("a\"b\n"), "\"a\\\"b\\n\"");
    }
}
