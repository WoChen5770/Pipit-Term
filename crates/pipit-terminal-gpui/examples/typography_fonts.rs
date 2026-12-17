//! Capture six bundled fonts with the production terminal renderer.
//! Run with a screenshot directory argument; this fixture uses isolated offline engines.
use gpui_kit::test::TestWindowExt;
use gpui_kit::*;
use pipit_core::{AppSettings, TerminalSize};
use pipit_terminal::TerminalEngine;
use pipit_terminal_gpui::TerminalView;
use pipit_terminal_gpui::fonts::{
    BUNDLED_FONT_FAMILIES, refresh_font_names, register_terminal_fonts, terminal_font_catalog,
};
use std::sync::Arc;
use std::time::Duration;
struct Specimen {
    terminal: Entity<TerminalView>,
    family: String,
}
impl Render for Specimen {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(0x111316))
            .child(
                div()
                    .flex_shrink_0()
                    .px(px(10.0))
                    .py(px(6.0))
                    .text_color(rgb(0xDDE2EB))
                    .child(self.family.clone()),
            )
            .child(div().flex_1().min_h_0().child(self.terminal.clone()))
    }
}
fn main() {
    let cell_width_multiplier = std::env::args()
        .nth(2)
        .and_then(|value| value.parse::<f32>().ok())
        .unwrap_or(1.2);
    let output = std::path::PathBuf::from(std::env::args().nth(1).unwrap());
    std::fs::create_dir_all(&output).unwrap();
    gpui_kit::application().with_assets(gpui_kit::assets::AllAssets).run(move|cx|{
  gpui_kit::init(cx);register_terminal_fonts(cx);
  cx.spawn(async move|cx|{
   for (i,family) in BUNDLED_FONT_FAMILIES.into_iter().enumerate(){
    for ligatures in [true,false]{
     let settings=AppSettings{font_family:family.into(),font_size:18.0,cell_width_multiplier,font_ligatures:ligatures,..Default::default()};
     let engine=Arc::new(TerminalEngine::new_offline(TerminalSize::new(52,8),0,settings.palette.clone()));
     engine.feed_bytes("0O 1lI 0123456789  -> != ===\r\n中文终端 · 日本語 · 한국어  😀\r\n\x1b[1mBold\x1b[0m · \x1b[3mItalic\x1b[0m ·     \r\n┌──────────┬──────────┐\r\n│ pipit    │ online   │\r\n└──────────┴──────────┘".as_bytes());
     let (handle,_)=cx.update(|cx|{
      gpui_kit::open_window(WindowOptions{window_bounds:Some(WindowBounds::Windowed(Bounds::centered(None,size(px(900.0),px(320.0)),cx))),..Default::default()},cx,|window,cx|{
       refresh_font_names(window,cx);let catalog=terminal_font_catalog(window,cx);
       assert!(catalog.iter().any(|f|f.family==family&&f.bundled));
       cx.new(|cx|Specimen{terminal:cx.new(|cx|TerminalView::new_typography_preview(engine,&settings,cx)),family:format!("{family} · 18px · width {}% · ligatures {ligatures}", cell_width_multiplier * 100.0)})
      }).unwrap()
     });
     cx.background_executor().timer(Duration::from_millis(80)).await;
     cx.update(|cx|cx.update_window(handle.into(),|_,window,cx|{
      window.render_frame(cx);window.render_to_image().unwrap().save(output.join(format!("font-{i}-ligatures-{ligatures}.png"))).unwrap();window.remove_window();
     }).unwrap());
    }
   }
   cx.update(|cx|{eprintln!("Six font native specimens captured");cx.quit();});
  }).detach();
 });
}
