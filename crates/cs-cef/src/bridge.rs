//! A tiny page ↔ shell channel built on `console.debug`.
//!
//! `Frame::execute_java_script` returns nothing, so injected snippets
//! report back by logging `TOKEN|kind|id|ok|payload`; `on_console_message`
//! recognises the random per-session token, swallows the message and turns
//! it into a [`cs_api::TabEvent`]. No render-process IPC is needed.

use cs_api::{HintKind, HintTarget, Rect, TabEvent};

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

/// Evaluate `code` (as the console would) and report the result.
pub fn eval_snippet(token: &str, id: u64, code: &str) -> String {
    format!(
        r#"(function(){{
var T={tok},I={id};
function fmt(v,d){{d=d||0;try{{
 if(v===undefined)return 'undefined'; if(v===null)return 'null';
 var t=typeof v;
 if(t==='string')return d?JSON.stringify(v):v;
 if(t==='function')return 'ƒ '+(v.name||'anonymous')+'()';
 if(t==='symbol'||t==='bigint'||t!=='object')return String(v);
 if(v instanceof Error)return v.name+': '+v.message;
 if(typeof Node!=='undefined'&&v instanceof Node)return '<'+(v.nodeName||'').toLowerCase()+(v.id?' id="'+v.id+'"':'')+'>';
 if(Array.isArray(v)){{if(d>1)return '[…]';return '['+v.slice(0,50).map(function(x){{return fmt(x,d+1)}}).join(', ')+(v.length>50?', …':'')+']';}}
 if(d>1)return '{{…}}';
 var ks=Object.keys(v).slice(0,30);
 return '{{'+ks.map(function(k){{return k+': '+fmt(v[k],d+1)}}).join(', ')+'}}';
}}catch(e){{return String(v)}}}}
function send(ok,v){{console.debug(T+'|eval|'+I+'|'+(ok?1:0)+'|'+v);}}
try{{var r=(0,eval)({code});
 if(r&&typeof r.then==='function')r.then(function(v){{send(1,fmt(v))}},function(e){{send(0,fmt(e))}});
 else send(1,fmt(r));
}}catch(e){{send(0,(e&&e.stack)?String(e.stack).split('\n').slice(0,3).join(' | '):fmt(e));}}
}})();"#,
        tok = js_string(token),
        code = js_string(code),
    )
}

/// Collect visible clickable elements (Vimium-style) in device pixels.
pub fn hints_snippet(token: &str) -> String {
    format!(
        r#"(function(){{
var T={tok},out=[],dpr=window.devicePixelRatio||1,vw=innerWidth,vh=innerHeight;
var sel='a[href],button,input:not([type=hidden]),select,textarea,summary,[onclick],[role=button],[role=link],[role=tab],[role=menuitem],[role=checkbox],[role=option],[tabindex]:not([tabindex="-1"]),[contenteditable=""],[contenteditable=true]';
var els=document.querySelectorAll(sel);
for(var i=0;i<els.length&&out.length<400;i++){{var e=els[i];var rs=e.getClientRects();if(!rs.length)continue;var r=rs[0];
 if(r.width<2||r.height<2||r.bottom<=0||r.right<=0||r.top>=vh||r.left>=vw)continue;
 var st=getComputedStyle(e);if(st.visibility==='hidden'||st.display==='none'||parseFloat(st.opacity)===0)continue;
 var cx=Math.min(Math.max(r.left+Math.min(r.width,24)/2,0),vw-1),cy=Math.min(Math.max(r.top+r.height/2,0),vh-1);
 var top=document.elementFromPoint(cx,cy);if(top&&top!==e&&!e.contains(top)&&!top.contains(e))continue;
 var tag=e.tagName.toUpperCase();var kind=tag==='A'?'link':(tag==='INPUT'||tag==='TEXTAREA'||tag==='SELECT'||e.isContentEditable)?'input':'button';
 var txt=String(e.innerText||e.value||e.placeholder||e.title||e.getAttribute('aria-label')||'').replace(/\s+/g,' ').trim().slice(0,60).toWellFormed();
 var href=(e.href&&e.href.baseVal!==undefined)?new URL(e.href.baseVal,document.baseURI).href:String(e.href||'');
 out.push([Math.round(r.left*dpr),Math.round(r.top*dpr),Math.round(r.width*dpr),Math.round(r.height*dpr),kind,encodeURIComponent(href.toWellFormed()),encodeURIComponent(txt)].join(','));
}}
console.debug(T+'|hints|0|1|'+out.join(';'));
}})();"#,
        tok = js_string(token)
    )
}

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

/// Parse a bridge message (already stripped of the token).
pub fn parse(msg: &str) -> Option<TabEvent> {
    let mut it = msg.splitn(5, '|');
    let _empty = it.next()?; // text before the first '|' (empty)
    let kind = it.next()?;
    let id: u64 = it.next()?.parse().ok()?;
    let ok = it.next()? == "1";
    let payload = it.next().unwrap_or("");
    match kind {
        "eval" => Some(TabEvent::JsResult {
            id,
            result: if ok {
                Ok(payload.to_string())
            } else {
                Err(payload.to_string())
            },
        }),
        "hints" => {
            let mut v = Vec::new();
            for item in payload.split(';').filter(|s| !s.is_empty()) {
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
            Some(TabEvent::HintTargets(v))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parse_messages() {
        let e = parse("|eval|7|1|42").unwrap();
        assert_eq!(
            e,
            TabEvent::JsResult {
                id: 7,
                result: Ok("42".into())
            }
        );
        let e = parse(
            "|hints|0|1|10,20,30,40,link,https%3A%2F%2Fa.b%2Fc,Hello%20world;1,2,3,4,input,,",
        )
        .unwrap();
        match e {
            TabEvent::HintTargets(v) => {
                assert_eq!(v.len(), 2);
                assert_eq!(v[0].url.as_deref(), Some("https://a.b/c"));
                assert_eq!(v[0].text, "Hello world");
                assert_eq!(v[1].kind, HintKind::Input);
            }
            _ => panic!(),
        }
        assert_eq!(percent_decode("%é%4a%4"), "%éJ%4");
        assert_eq!(js_string("a\"b\n"), "\"a\\\"b\\n\"");
    }
}
