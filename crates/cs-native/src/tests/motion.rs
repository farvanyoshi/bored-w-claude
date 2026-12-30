//! CSS animations, transitions and `element.animate()`, on a clock the test
//! moves.

use super::*;

struct M {
    h: H,
    clock: Arc<crate::anim::ManualClock>,
}

impl M {
    fn open(body: &str) -> M {
        let page = format!(
            "<!doctype html><style>body {{ margin: 0; background: white }}
             div {{ width: 100px; height: 20px }}</style>{body}"
        );
        let dir = fixture(&[("index.html", &page)]);
        let url = format!("file://{}/index.html", dir.display());
        let opts = NativeOptions {
            file_access: true,
            ..NativeOptions::default()
        };
        let mut engine = NativeEngine::new(opts, Arc::new(|| {}));
        let vp = Viewport {
            width: 800,
            height: 600,
            scale: 1.0,
        };
        let clock = Arc::new(crate::anim::ManualClock::default());
        let mut core = TabCore::new(engine.shared.clone(), vp);
        core.clock = clock.clone();
        let core = Rc::new(RefCell::new(core));
        engine.tabs.push(Rc::downgrade(&core));
        let mut tab = NativeTab::new(core.clone());
        tab.navigate(&url);
        let mut h = H {
            engine,
            core,
            tab,
            events: Vec::new(),
            dir,
        };
        h.wait("page to render", |h| {
            h.core.borrow().load_fired() && h.tab.frame().width == 800
        });
        h.pump();
        M { h, clock }
    }

    /// Let `ms` pass.
    fn at(&mut self, ms: u64) {
        self.clock.advance(ms);
        self.h.pump();
        self.h.pump();
    }

    fn js(&mut self, code: &str) -> String {
        self.h.js(code)
    }

    /// A computed value of the element `id`.
    fn style(&mut self, id: &str, prop: &str) -> String {
        self.js(&format!(
            "getComputedStyle({id}).getPropertyValue('{prop}')"
        ))
    }

    fn sleeping(&self) -> bool {
        self.h.core.borrow().next_wakeup().is_none()
    }
}

#[test]
fn a_css_animation_plays_and_ends() {
    let mut m = M::open(
        "<style>@keyframes grow { from { width: 0px } to { width: 200px } }
         #a { background: rgb(255, 0, 0); animation: grow 1s linear }</style>
         <div id=a></div>",
    );
    assert_eq!(m.style("a", "width"), "0px");
    assert_eq!(m.h.px(5, 5), [255, 255, 255]);
    assert!(!m.sleeping());
    m.at(250);
    assert_eq!(m.style("a", "width"), "50px");
    assert_eq!(m.h.px(45, 5), [255, 0, 0]);
    assert_eq!(m.h.px(55, 5), [255, 255, 255]);
    m.at(500);
    assert_eq!(m.style("a", "width"), "150px");
    // without a fill mode the element is itself again
    m.at(300);
    assert_eq!(m.style("a", "width"), "100px");
    assert!(m.sleeping(), "a finished animation asks for nothing");
}

#[test]
fn fill_delay_direction_and_pause() {
    let mut m = M::open(
        "<style>@keyframes w { from { width: 10px } to { width: 110px } }
         #a { animation: w 1s linear 1s both }
         #b { animation: w 1s linear infinite alternate }
         #c { animation: w 1s linear forwards }
         .stop { animation-play-state: paused !important }</style>
         <div id=a></div><div id=b></div><div id=c></div>",
    );
    assert_eq!(m.style("a", "width"), "10px", "filled backwards");
    m.at(1500);
    assert_eq!(m.style("a", "width"), "60px");
    assert_eq!(m.style("b", "width"), "60px", "on its way back");
    assert_eq!(m.style("c", "width"), "110px");
    m.js("b.className = 'stop'");
    m.at(5000);
    assert_eq!(m.style("a", "width"), "110px", "filled forwards");
    assert_eq!(m.style("b", "width"), "60px", "paused");
    assert!(m.sleeping());
    m.js("b.className = ''");
    m.at(250);
    assert_eq!(m.style("b", "width"), "35px", "goes on from there");
    assert!(!m.sleeping());
    m.js("b.style.display = 'none'");
    m.at(100);
    assert!(m.sleeping());
}

#[test]
fn keyframe_steps_percentages_and_discrete_values() {
    let mut m = M::open(
        "<style>@keyframes k { 0% { width: 0px; text-align: left; color: rgb(0,0,0) }
                               50% { width: 100px; animation-timing-function: step-end }
                               100% { width: 200px; text-align: right; color: rgb(200,0,0) } }
         #a { animation: k 1s linear forwards }</style><div id=a></div>",
    );
    m.at(250);
    assert_eq!(m.style("a", "width"), "50px");
    assert_eq!(m.style("a", "text-align"), "left");
    assert_eq!(m.style("a", "color"), "rgb(50, 0, 0)");
    m.at(500);
    assert_eq!(
        m.style("a", "width"),
        "100px",
        "a step at the second keyframe"
    );
    assert_eq!(m.style("a", "text-align"), "right");
}

#[test]
fn animation_events_reach_scripts() {
    let mut m = M::open(
        "<style>@keyframes w { to { width: 200px } }</style><div id=a></div>
         <script>
         const log = [];
         for (const t of ['animationstart', 'animationiteration', 'animationcancel'])
           a.addEventListener(t, (e) => log.push(e.type + ' ' + e.animationName + ' ' + e.elapsedTime));
         a.onanimationend = (e) => log.push('end ' + e.elapsedTime + ' ' + (e instanceof AnimationEvent));
         a.style.animation = 'w 0.5s 2';
         </script>",
    );
    m.at(100);
    assert_eq!(m.js("log.join()"), "animationstart w 0");
    m.at(500);
    m.at(500);
    assert_eq!(
        m.js("log.join()"),
        "animationstart w 0,animationiteration w 0.5,end 1 true"
    );
    m.js("log.length = 0; a.style.animation = 'w 9s'");
    m.at(100);
    m.js("a.style.animation = ''");
    m.at(100);
    assert!(m.js("log.join()").contains("animationcancel w"));
}

#[test]
fn a_transition_runs_from_the_old_value_to_the_new() {
    let mut m = M::open(
        "<style>#a { background: rgb(0,0,0); transition: width 1s linear, opacity 1s linear 0.5s }
         #a.wide { width: 300px; opacity: 0 }</style><div id=a></div>
         <script>
         const log = [];
         for (const t of ['transitionrun', 'transitionstart', 'transitionend', 'transitioncancel'])
           a.addEventListener(t, (e) => log.push(t.slice(10) + ' ' + e.propertyName));
         </script>",
    );
    assert!(m.sleeping());
    m.js("a.className = 'wide'");
    // the first frame still shows the old value
    assert_eq!(m.style("a", "width"), "100px");
    m.at(500);
    assert_eq!(m.style("a", "width"), "200px");
    assert_eq!(m.style("a", "opacity"), "1");
    assert_eq!(m.h.px(195, 5), [0, 0, 0]);
    assert_eq!(m.h.px(205, 5), [255, 255, 255]);
    m.at(500);
    assert_eq!(m.style("a", "width"), "300px");
    assert_eq!(m.style("a", "opacity"), "0.5");
    m.at(500);
    assert_eq!(m.style("a", "opacity"), "0");
    assert!(m.sleeping());
    let log = m.js("log.join()");
    for want in ["run width", "start width", "end width", "end opacity"] {
        assert!(log.contains(want), "{want}: {log}");
    }
    assert!(!log.contains("cancel"), "{log}");
}

#[test]
fn a_transition_turns_around_where_it_is() {
    let mut m = M::open(
        "<style>#a { transition: width 1s linear } #a.wide { width: 300px }</style><div id=a></div>",
    );
    m.js("a.className = 'wide'");
    m.at(500);
    assert_eq!(m.style("a", "width"), "200px");
    m.js("a.className = ''");
    assert_eq!(m.style("a", "width"), "200px");
    m.at(500);
    assert_eq!(m.style("a", "width"), "150px");
    m.at(600);
    assert_eq!(m.style("a", "width"), "100px");
}

#[test]
fn inherited_colour_transitions_once() {
    let mut m = M::open(
        "<style>div { transition: color 1s linear; color: rgb(0,0,0) }
         #a.red { color: rgb(200,0,0) } #b { color: inherit }</style>
         <div id=a><div id=b>x</div></div>",
    );
    m.js("a.className = 'red'");
    m.at(500);
    assert_eq!(m.style("a", "color"), "rgb(100, 0, 0)");
    assert_eq!(m.style("b", "color"), "rgb(100, 0, 0)");
}

#[test]
fn pseudo_elements_and_transforms_move() {
    let mut m = M::open(
        "<style>@keyframes r { to { transform: translateX(400px) } }
         @keyframes turn { to { transform: rotate(360deg) } }
         #a::after { content: ''; display: block; width: 20px; height: 20px;
                     background: rgb(0,0,255); animation: r 1s linear infinite }
         #b { animation: turn 1s linear infinite; width: 40px; height: 10px; margin-top: 40px;
              background: rgb(0,128,0) }</style>
         <div id=a></div><div id=b></div>",
    );
    assert_eq!(m.h.px(5, 5), [0, 0, 255]);
    assert_eq!(m.h.px(15, 65), [0, 128, 0], "lying flat");
    m.at(250);
    assert_eq!(m.h.px(5, 5), [255, 255, 255]);
    assert_eq!(m.h.px(105, 5), [0, 0, 255]);
    assert_eq!(m.h.px(5, 65), [255, 255, 255], "a quarter turn");
    assert_eq!(m.h.px(20, 80), [0, 128, 0]);
}

#[test]
fn what_is_out_of_view_asks_for_no_frames() {
    let mut m = M::open(
        "<style>@keyframes w { to { width: 200px } }
         #far { margin-top: 2000px; animation: w 1s linear infinite }
         #gone { visibility: hidden; animation: w 1s linear infinite }
         #clear { opacity: 0 } #clear > div { animation: w 1s linear infinite }</style>
         <div id=gone></div><div id=clear><div></div></div><div id=far></div>",
    );
    m.at(100);
    assert!(m.sleeping());
    m.js("scrollTo(0, 1800)");
    m.at(100);
    assert!(!m.sleeping(), "scrolled into view");
}

#[test]
fn element_animate_plays_and_reports() {
    let mut m = M::open(
        "<div id=a></div><script>
         const log = [];
         const x = a.animate([{ width: '0px' }, { width: '200px' }], 1000);
         x.onfinish = (e) => log.push('finish ' + e.currentTime);
         x.finished.then((v) => log.push('promise ' + (v === x)));
         </script>",
    );
    assert_eq!(m.style("a", "width"), "0px");
    assert_eq!(
        m.js("[x.playState, a.getAnimations().length, document.getAnimations()[0] === x].join()"),
        "running,1,true"
    );
    m.at(250);
    assert_eq!(m.style("a", "width"), "50px");
    assert_eq!(m.js("x.currentTime"), "250");
    m.js("x.pause()");
    m.at(5000);
    assert_eq!(m.style("a", "width"), "50px");
    assert!(m.sleeping());
    m.js("x.currentTime = 500");
    assert_eq!(m.style("a", "width"), "100px");
    m.js("x.play()");
    m.at(600);
    assert_eq!(m.style("a", "width"), "100px", "over: no fill");
    assert_eq!(m.js("log.join()"), "finish 1000,promise true");
    assert_eq!(
        m.js("[x.playState, a.getAnimations().length].join()"),
        "finished,0"
    );
    assert!(m.sleeping());
}

#[test]
fn element_animate_forms_fill_reverse_and_cancel() {
    let mut m = M::open("<div id=a></div><div id=b></div>");
    m.js("globalThis.x = a.animate({ width: ['0px', '40px'], opacity: [0, 1] }, { duration: 100, fill: 'forwards' })");
    m.at(500);
    assert_eq!(m.style("a", "width"), "40px");
    m.js("x.commitStyles(); x.cancel()");
    m.at(100);
    assert_eq!(m.style("a", "width"), "40px", "committed");
    assert_eq!(m.js("[x.playState, x.currentTime].join()"), "idle,");
    m.js("globalThis.y = b.animate([{ width: '0px' }, { width: '200px' }], { duration: 1000, easing: 'steps(4, end)', iterations: Infinity })");
    m.at(600);
    assert_eq!(m.style("b", "width"), "100px");
    m.js("y.reverse()");
    m.at(200);
    assert_eq!(m.style("b", "width"), "50px");
    m.js("y.finish !== undefined && y.cancel()");
    assert_eq!(m.style("b", "width"), "100px");
    assert_eq!(
        m.js("try { b.animate([], { duration: -1 }); 'no' } catch (e) { e.name }"),
        "TypeError"
    );
}

#[test]
fn a_very_long_transition_holds_nothing_up() {
    let mut m = M::open(
        "<style>#a { transition: background-color 9999s } #a.x { background-color: red }</style>
         <div id=a></div>",
    );
    m.js("a.className = 'x'");
    m.at(100);
    assert!(m.h.core.borrow().is_settled());
}

#[test]
fn shadow_trees_animate_with_their_own_keyframes() {
    let mut m = M::open(
        "<style>@keyframes w { from { width: 0px } to { width: 400px } }
         @keyframes tall { from { height: 0px } to { height: 100px } }</style>
         <div id=host></div><div id=other></div>
         <script>
         const root = host.attachShadow({ mode: 'open' });
         root.innerHTML = `<style>
           @keyframes w { from { width: 0px } to { width: 200px } }
           @keyframes dim { from { opacity: 1 } to { opacity: 0 } }
           :host { animation: dim 1s linear forwards }
           #own { animation: w 1s linear forwards }
           #outer { animation: tall 1s linear forwards }
           #turn { width: 100px; transition: width 1s linear }</style>
           <div id=own></div><div id=outer></div><div id=turn></div>`;
         other.attachShadow({ mode: 'open' }).innerHTML =
           '<style>#x { animation: w 1s linear forwards }</style><div id=x></div>';
         window.read = (id, p) => getComputedStyle(root.getElementById(id)).getPropertyValue(p);
         </script>",
    );
    m.js("root.getElementById('turn').style.width = '300px'");
    m.at(500);
    assert_eq!(m.js("read('own', 'width')"), "100px", "its tree's first");
    assert_eq!(m.js("read('outer', 'height')"), "50px", "the document's");
    assert_eq!(m.style("host", "opacity"), "0.5", ":host");
    assert_eq!(m.js("read('turn', 'width')"), "200px");
    let x = "getComputedStyle(other.shadowRoot.getElementById('x')).width";
    assert_eq!(m.js(x), "200px", "no other tree's keyframes");
    m.at(600);
    assert!(m.sleeping());
}

#[test]
fn a_colour_moving_outside_reaches_into_a_shadow_tree() {
    let mut m = M::open(
        "<style>@keyframes c { from { color: rgb(0, 0, 0) } to { color: rgb(200, 0, 0) } }
         #host { animation: c 1s linear }</style><div id=host></div>
         <script>
         const root = host.attachShadow({ mode: 'open' });
         root.innerHTML = '<span id=s>x</span>';
         </script>",
    );
    m.at(500);
    let colour = "getComputedStyle(root.getElementById('s')).color";
    assert_eq!(m.js(colour), "rgb(100, 0, 0)");
}

#[test]
fn keyframes_that_come_later_start_and_go() {
    let mut m = M::open(
        "<style>#a, #b { animation: later 1000ms linear infinite }</style>
         <div id=a></div><section id=host></section>
         <script>
           host.attachShadow({ mode: 'open' }).innerHTML =
             '<style>p { animation: own 1000ms linear infinite }</style><p>x</p>';
           var p = host.shadowRoot.querySelector('p');
           function add(to, css) {
             const s = document.createElement('style');
             s.textContent = css;
             return to.appendChild(s);
           }
         </script>",
    );
    m.at(100);
    assert_eq!(m.style("a", "opacity"), "1");
    m.js(
        "var s = add(document.head, '@keyframes later { from { opacity: 0 } to { opacity: 1 } }')",
    );
    m.at(0);
    m.at(500);
    assert_eq!(m.style("a", "opacity"), "0.5");
    // a tree's own ones too
    m.js("add(host.shadowRoot, '@keyframes own { from { opacity: 0 } to { opacity: 1 } }')");
    m.at(0);
    m.at(500);
    assert_eq!(m.style("p", "opacity"), "0.5");
    m.js("s.remove()");
    m.at(100);
    assert_eq!(m.style("a", "opacity"), "1");
}

#[test]
fn a_panel_slides_open_with_grid_rows() {
    let mut m = M::open(
        "<style>#a { display: grid; grid-template-rows: 0fr; height: auto;
                     transition: grid-template-rows 1s linear }
         #a > div { height: auto; overflow: hidden } #a.open { grid-template-rows: 1fr }
         p { margin: 0; height: 80px }</style>
         <div id=a><div id=in><p></p></div></div>",
    );
    let height = "in.offsetHeight";
    let height = height.replace("in.", "document.getElementById('in').");
    assert_eq!(m.js(&height), "0");
    m.js("a.className = 'open'; a.offsetHeight");
    m.at(500);
    assert_eq!(m.js(&height), "40");
    m.at(600);
    assert_eq!(m.js(&height), "80");
    assert!(m.sleeping());
}

#[test]
fn what_has_nothing_between_changes_at_once() {
    let mut m = M::open(
        "<style>div { transition: all 1s linear } #a, #b { height: 10px }
         .on { height: auto !important; opacity: 0 }
         #b { transition-behavior: allow-discrete }
         #c { width: 100% } .side { width: calc(100% - 200px) !important }</style>
         <div id=a></div><div id=b></div><div id=c></div>",
    );
    m.js("window.log = []; document.addEventListener('transitionrun', e => log.push(e.target.id + ' ' + e.propertyName));
          a.className = b.className = 'on'; c.className = 'side'; a.offsetHeight");
    m.at(250);
    assert_eq!(m.style("a", "height"), "0px");
    assert_eq!(m.style("b", "height"), "10px");
    assert_eq!(m.style("a", "opacity"), "0.75");
    assert_eq!(m.style("c", "width"), "750px");
    m.at(500);
    assert_eq!(m.style("b", "height"), "0px");
    assert_eq!(
        m.js("log.sort().join()"),
        "a opacity,b height,b opacity,c width"
    );
}
