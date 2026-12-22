use gstreamer::prelude::*;
use gtk4::gdk;
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use rustypipe::client::RustyPipe;
use rustypipe::validate::track_related_id;
use std::cell::RefCell;
use std::os::unix::io::IntoRawFd;
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};
use tokio::runtime::Runtime;

mod local;

fn runtime() -> &'static Runtime {
    static RUNTIME: OnceLock<Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| Runtime::new().expect("Error al iniciar Tokio"))
}

#[derive(Clone, Debug)]
enum TrackSource {
    YouTube {
        video_id: String,
    },
    Local {
        uri: String,
        cover_bytes: Option<Vec<u8>>,
    },
}

#[derive(Clone, Debug)]
struct TrackInfo {
    source: TrackSource,
    titulo: String,
    artista: String,
    cover_url: Option<String>,
    duracion_secs: Option<u64>,
}

struct AppState {
    cola: Vec<TrackInfo>,
    indice_actual: Option<usize>,
    duracion_actual: Option<u64>,
}

fn cargar_css() {
    let provider = gtk4::CssProvider::new();
    provider.load_from_data(include_str!("style.css"));
    gtk4::style_context_add_provider_for_display(
        &gdk::Display::default().expect("No se encontró pantalla"),
        &provider,
        gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
}

fn formatear_tiempo(segundos: u64) -> String {
    let mins = segundos / 60;
    let secs = segundos % 60;
    format!("{}:{:02}", mins, secs)
}

async fn descargar_textura(url: String) -> Option<gdk::Texture> {
    let bytes = runtime()
        .spawn(async move {
            let resp = reqwest::get(&url).await.ok()?;
            resp.bytes().await.ok()
        })
        .await
        .ok()??;

    let glib_bytes = glib::Bytes::from(&bytes);
    gdk::Texture::from_bytes(&glib_bytes).ok()
}
async fn obtener_sugerencias(rp: Arc<RustyPipe>, consulta: String) -> Vec<TrackInfo> {
    let res = runtime()
        .spawn(async move { rp.query().music_search_tracks(&consulta).await })
        .await;

    if let Ok(Ok(data)) = res {
        return data
            .items
            .items
            .into_iter()
            .take(15)
            .map(|track| {
                let artista = track
                    .artists
                    .first()
                    .map(|a| a.name.clone())
                    .unwrap_or_else(|| "Desconocido".to_string());
                let cover_url = track.cover.first().map(|c| c.url.clone());

                TrackInfo {
                    source: TrackSource::YouTube { video_id: track.id },
                    titulo: track.name,
                    artista,
                    cover_url,
                    duracion_secs: track.duration.map(|d| d as u64),
                }
            })
            .collect();
    }

    Vec::new()
}
fn main() {
    gstreamer::init().expect("No se pudo inicializar GStreamer");
    gstgtk4::plugin_register_static().expect("No se pudo registrar el plugin gtk4paintablesink");

    let app = adw::Application::builder()
        .application_id("com.mint.applemusic")
        .build();

    app.connect_startup(|_| cargar_css());
    app.connect_activate(construir_ui);
    app.run();
}

fn construir_ui(app: &adw::Application) {
    let player = gstreamer::ElementFactory::make("playbin")
        .build()
        .expect("No se pudo crear playbin");

    let proceso_ytdlp: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));
    let rp = Arc::new(RustyPipe::new());
    let state = Rc::new(RefCell::new(AppState {
        cola: Vec::new(),
        indice_actual: None,
        duracion_actual: None,
    }));

    // =========================================================================
    // 1. SIDEBAR IZQUIERDA (Navegación, búsqueda, carpeta sincronizada)
    // =========================================================================
    let sidebar_left = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(12)
        .width_request(220)
        .css_classes(vec!["sidebar-left"])
        .build();

    let left_inner = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(12)
        .margin_top(16)
        .margin_bottom(14)
        .margin_start(14)
        .margin_end(14)
        .vexpand(true)
        .build();

    let brand_box = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(2)
        .build();

    let logo_lbl = gtk4::Label::builder()
        .label("Music Mint")
        .xalign(0.0)
        .css_classes(vec!["section-title"])
        .build();

    let lbl_stats = gtk4::Label::builder()
        .label("Biblioteca lista")
        .xalign(0.0)
        .css_classes(vec!["subtitle-dim"])
        .build();

    brand_box.append(&logo_lbl);
    brand_box.append(&lbl_stats);

    let entrada_busqueda = gtk4::SearchEntry::builder()
        .placeholder_text("Buscar música...")
        .build();

    let lbl_nav_bib = gtk4::Label::builder()
        .label("BIBLIOTECA")
        .xalign(0.0)
        .margin_top(6)
        .css_classes(vec!["sidebar-section-label"])
        .build();

    let btn_inicio = gtk4::Button::builder()
        .label("Explorar")
        .icon_name("go-home-symbolic")
        .css_classes(vec!["nav-btn", "nav-btn-active"])
        .halign(gtk4::Align::Fill)
        .build();

    let btn_local = gtk4::Button::builder()
        .label("Música local")
        .icon_name("folder-music-symbolic")
        .css_classes(vec!["nav-btn"])
        .halign(gtk4::Align::Fill)
        .build();

    let btn_ver_video = gtk4::ToggleButton::builder()
        .label("Reproductor de video")
        .icon_name("camera-video-symbolic")
        .css_classes(vec!["nav-btn"])
        .halign(gtk4::Align::Fill)
        .build();

    let spacer_left = gtk4::Box::builder().vexpand(true).build();

    let music_dir_text = local::default_music_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "Sin carpeta detectada".to_string());

    let sync_box = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(2)
        .build();

    let lbl_sync_title = gtk4::Label::builder()
        .label("● Carpeta sincronizada")
        .xalign(0.0)
        .css_classes(vec!["subtitle-dim"])
        .build();

    let lbl_sync_path = gtk4::Label::builder()
        .label(&music_dir_text)
        .xalign(0.0)
        .ellipsize(gtk4::pango::EllipsizeMode::Start)
        .css_classes(vec!["subtitle-dim"])
        .build();

    sync_box.append(&lbl_sync_title);
    sync_box.append(&lbl_sync_path);

    left_inner.append(&brand_box);
    left_inner.append(&entrada_busqueda);
    left_inner.append(&lbl_nav_bib);
    left_inner.append(&btn_inicio);
    left_inner.append(&btn_local);
    left_inner.append(&btn_ver_video);
    left_inner.append(&spacer_left);
    left_inner.append(&sync_box);
    sidebar_left.append(&left_inner);

    // =========================================================================
    // 2. ÁREA CENTRAL (Encabezado, chips, lista / video incrustado)
    // =========================================================================
    let main_area = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(12)
        .hexpand(true)
        .vexpand(true)
        .css_classes(vec!["main-canvas"])
        .build();

    let main_inner = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(12)
        .margin_top(20)
        .margin_bottom(16)
        .margin_start(24)
        .margin_end(24)
        .vexpand(true)
        .build();

    let lbl_seccion = gtk4::Label::builder()
        .label("Inicio y recomendaciones")
        .xalign(0.0)
        .css_classes(vec!["hero-title"])
        .build();

    let lbl_subtitulo = gtk4::Label::builder()
        .label("Busca canciones en línea o abre tu biblioteca local.")
        .xalign(0.0)
        .css_classes(vec!["subtitle-dim"])
        .build();

    // Chips de filtro rápido
    let chips_box = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(8)
        .margin_top(4)
        .build();

    let chip_todo = gtk4::ToggleButton::builder()
        .label("Todo")
        .active(true)
        .css_classes(vec!["filter-chip"])
        .build();

    let chip_local = gtk4::ToggleButton::builder()
        .label("Local")
        .css_classes(vec!["filter-chip"])
        .build();

    let chip_video = gtk4::ToggleButton::builder()
        .label("Video")
        .css_classes(vec!["filter-chip"])
        .build();

    chips_box.append(&chip_todo);
    chips_box.append(&chip_local);
    chips_box.append(&chip_video);

    // Widget donde se renderizará el video incrustado
    let video_picture = gtk4::Picture::builder()
        .hexpand(true)
        .vexpand(true)
        .can_shrink(true)
        .css_classes(vec!["cover-art"])
        .build();

    if let Ok(sink) = gstreamer::ElementFactory::make("gtk4paintablesink").build() {
        let paintable = sink.property::<gdk::Paintable>("paintable");
        video_picture.set_paintable(Some(&paintable));
        player.set_property("video-sink", &sink);
    }

    let lista_resultados = gtk4::ListBox::builder()
        .selection_mode(gtk4::SelectionMode::Single)
        .activate_on_single_click(true)
        .css_classes(vec!["main-canvas"])
        .build();

    let scroll_resultados = gtk4::ScrolledWindow::builder()
        .vexpand(true)
        .child(&lista_resultados)
        .build();

    let main_stack = gtk4::Stack::builder().vexpand(true).hexpand(true).build();
    main_stack.add_named(&scroll_resultados, Some("lista"));
    main_stack.add_named(&video_picture, Some("video"));
    main_stack.set_visible_child_name("lista");

    main_inner.append(&lbl_seccion);
    main_inner.append(&lbl_subtitulo);
    main_inner.append(&chips_box);
    main_inner.append(&main_stack);
    main_area.append(&main_inner);

    // =========================================================================
    // 3. SIDEBAR DERECHA (A continuación / Cola)
    // =========================================================================
    let sidebar_right = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(12)
        .width_request(260)
        .css_classes(vec!["sidebar-right"])
        .build();

    let right_inner = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(10)
        .margin_top(16)
        .margin_bottom(14)
        .margin_start(14)
        .margin_end(14)
        .vexpand(true)
        .build();

    let cola_header = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(8)
        .build();

    let lbl_cola_titulo = gtk4::Label::builder()
        .label("A continuación")
        .xalign(0.0)
        .hexpand(true)
        .css_classes(vec!["section-title"])
        .build();

    let btn_limpiar_cola = gtk4::Button::builder()
        .label("Limpiar")
        .css_classes(vec!["control-btn"])
        .build();

    cola_header.append(&lbl_cola_titulo);
    cola_header.append(&btn_limpiar_cola);

    // Tarjeta "Sonando" en la columna derecha
    let card_sonando = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(10)
        .css_classes(vec!["card-surface"])
        .build();

    let img_sonando_side = gtk4::Picture::builder()
        .width_request(40)
        .height_request(40)
        .css_classes(vec!["cover-art"])
        .build();

    let sonando_textos = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(1)
        .valign(gtk4::Align::Center)
        .hexpand(true)
        .build();

    let lbl_sonando_tag = gtk4::Label::builder()
        .label("Sonando")
        .xalign(0.0)
        .css_classes(vec!["sidebar-section-label"])
        .build();

    let lbl_sonando_titulo = gtk4::Label::builder()
        .label("Sin reproducción")
        .xalign(0.0)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .build();

    let lbl_sonando_artista = gtk4::Label::builder()
        .label("—")
        .xalign(0.0)
        .css_classes(vec!["subtitle-dim"])
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .build();

    sonando_textos.append(&lbl_sonando_tag);
    sonando_textos.append(&lbl_sonando_titulo);
    sonando_textos.append(&lbl_sonando_artista);
    card_sonando.append(&img_sonando_side);
    card_sonando.append(&sonando_textos);

    let lbl_siguientes = gtk4::Label::builder()
        .label("SIGUIENTES EN COLA")
        .xalign(0.0)
        .margin_top(6)
        .css_classes(vec!["sidebar-section-label"])
        .build();

    let lista_cola = gtk4::ListBox::builder()
        .selection_mode(gtk4::SelectionMode::None)
        .css_classes(vec!["sidebar-right"])
        .build();

    let scroll_cola = gtk4::ScrolledWindow::builder()
        .vexpand(true)
        .child(&lista_cola)
        .build();

    right_inner.append(&cola_header);
    right_inner.append(&card_sonando);
    right_inner.append(&lbl_siguientes);
    right_inner.append(&scroll_cola);
    sidebar_right.append(&right_inner);

    // =========================================================================
    // 4. BARRA INFERIOR DE REPRODUCCIÓN (Bottom Player Bar)
    // =========================================================================
    let bottom_player = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(16)
        .css_classes(vec!["bottom-player"])
        .build();

    // Izquierda: carátula + título/artista + badge
    let now_left = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(12)
        .width_request(260)
        .valign(gtk4::Align::Center)
        .build();

    let img_actual = gtk4::Picture::builder()
        .width_request(44)
        .height_request(44)
        .css_classes(vec!["cover-art"])
        .build();

    let info_izq = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(2)
        .valign(gtk4::Align::Center)
        .hexpand(true)
        .build();

    let titulo_y_badge = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(6)
        .build();

    let lbl_titulo_actual = gtk4::Label::builder()
        .label("Sin reproducción")
        .xalign(0.0)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .build();

    let badge_formato = gtk4::Label::builder()
        .label("AUDIO")
        .css_classes(vec!["badge-lossless"])
        .valign(gtk4::Align::Center)
        .build();

    titulo_y_badge.append(&lbl_titulo_actual);
    titulo_y_badge.append(&badge_formato);

    let lbl_artista_actual = gtk4::Label::builder()
        .label("Busca una canción para empezar")
        .xalign(0.0)
        .css_classes(vec!["subtitle-dim"])
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .build();

    info_izq.append(&titulo_y_badge);
    info_izq.append(&lbl_artista_actual);
    now_left.append(&img_actual);
    now_left.append(&info_izq);

    // Centro: botones + barra de progreso
    let center_player = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(4)
        .hexpand(true)
        .valign(gtk4::Align::Center)
        .build();

    let controles_box = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(10)
        .halign(gtk4::Align::Center)
        .build();

    let btn_prev = gtk4::Button::builder()
        .icon_name("media-skip-backward-symbolic")
        .css_classes(vec!["control-btn"])
        .build();

    let btn_play = gtk4::Button::builder()
        .icon_name("media-playback-start-symbolic")
        .css_classes(vec!["accent-btn"])
        .width_request(36)
        .height_request(36)
        .build();

    let btn_next = gtk4::Button::builder()
        .icon_name("media-skip-forward-symbolic")
        .css_classes(vec!["control-btn"])
        .build();

    controles_box.append(&btn_prev);
    controles_box.append(&btn_play);
    controles_box.append(&btn_next);

    let progreso_box = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(8)
        .build();

    let lbl_tiempo_actual = gtk4::Label::builder()
        .label("0:00")
        .css_classes(vec!["subtitle-dim"])
        .build();

    let barra_progreso = gtk4::Scale::with_range(gtk4::Orientation::Horizontal, 0.0, 100.0, 1.0);
    barra_progreso.set_hexpand(true);
    barra_progreso.set_draw_value(false);

    let lbl_tiempo_total = gtk4::Label::builder()
        .label("0:00")
        .css_classes(vec!["subtitle-dim"])
        .build();

    progreso_box.append(&lbl_tiempo_actual);
    progreso_box.append(&barra_progreso);
    progreso_box.append(&lbl_tiempo_total);

    center_player.append(&controles_box);
    center_player.append(&progreso_box);

    // Derecha: volumen
    let vol_box = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(8)
        .halign(gtk4::Align::End)
        .width_request(140)
        .valign(gtk4::Align::Center)
        .build();

    let icon_vol = gtk4::Image::from_icon_name("audio-volume-high-symbolic");
    let slider_vol = gtk4::Scale::with_range(gtk4::Orientation::Horizontal, 0.0, 1.0, 0.05);
    slider_vol.set_value(0.8);
    slider_vol.set_width_request(95);
    slider_vol.set_draw_value(false);
    player.set_property("volume", 0.8f64);

    vol_box.append(&icon_vol);
    vol_box.append(&slider_vol);

    bottom_player.append(&now_left);
    bottom_player.append(&center_player);
    bottom_player.append(&vol_box);

    // =========================================================================
    // ENSAMBLADO DE LA VENTANA PRINCIPAL
    // =========================================================================
    let main_row = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .vexpand(true)
        .hexpand(true)
        .build();

    main_row.append(&sidebar_left);
    main_row.append(&main_area);
    main_row.append(&sidebar_right);

    let header = adw::HeaderBar::new();
    let root_box = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    root_box.append(&header);
    root_box.append(&main_row);
    root_box.append(&bottom_player);

    let ventana = adw::ApplicationWindow::builder()
        .application(app)
        .title("Music Mint")
        .default_width(1140)
        .default_height(720)
        .content(&root_box)
        .build();

    // =========================================================================
    // LÓGICA DE REPRODUCCIÓN Y NAVEGACIÓN
    // =========================================================================
    let stack_toggle = main_stack.clone();
    btn_ver_video.connect_toggled(move |btn| {
        if btn.is_active() {
            stack_toggle.set_visible_child_name("video");
        } else {
            stack_toggle.set_visible_child_name("lista");
        }
    });

    let btn_ver_video_chip = btn_ver_video.clone();
    chip_video.connect_toggled(move |c| {
        btn_ver_video_chip.set_active(c.is_active());
    });

    let stack_inicio = main_stack.clone();
    let btn_v_inicio = btn_ver_video.clone();
    let lbl_sec_inicio = lbl_seccion.clone();
    btn_inicio.connect_clicked(move |_| {
        btn_v_inicio.set_active(false);
        stack_inicio.set_visible_child_name("lista");
        lbl_sec_inicio.set_text("Inicio y recomendaciones");
    });

    // Función auxiliar para reproducir un TrackInfo
    let reproducir_track: Rc<dyn Fn(TrackInfo)> = {
        let player = player.clone();
        let proceso_ytdlp = proceso_ytdlp.clone();
        let lbl_titulo = lbl_titulo_actual.clone();
        let state_repro = state.clone();
        let lbl_artista = lbl_artista_actual.clone();
        let lbl_s_tit = lbl_sonando_titulo.clone();
        let lbl_s_art = lbl_sonando_artista.clone();
        let badge = badge_formato.clone();
        let img_actual = img_actual.clone();
        let img_side = img_sonando_side.clone();
        let btn_play = btn_play.clone();

        Rc::new(move |track: TrackInfo| {
            {
                let mut st = state_repro.borrow_mut();
                st.duracion_actual = track.duracion_secs;
            }

            lbl_titulo.set_text(&track.titulo);
            lbl_artista.set_text(&track.artista);
            lbl_s_tit.set_text(&track.titulo);
            lbl_s_art.set_text(&track.artista);
            btn_play.set_icon_name("media-playback-pause-symbolic");

            match &track.source {
                TrackSource::Local {
                    cover_bytes: Some(bytes),
                    ..
                } => {
                    badge.set_text("LOCAL");
                    let glib_bytes = glib::Bytes::from(bytes.as_slice());
                    if let Ok(tex) = gdk::Texture::from_bytes(&glib_bytes) {
                        img_actual.set_paintable(Some(&tex));
                        img_side.set_paintable(Some(&tex));
                    } else {
                        img_actual.set_paintable(Option::<&gdk::Texture>::None);
                        img_side.set_paintable(Option::<&gdk::Texture>::None);
                    }
                }
                TrackSource::Local {
                    cover_bytes: None, ..
                } => {
                    badge.set_text("LOCAL");
                    img_actual.set_paintable(Option::<&gdk::Texture>::None);
                    img_side.set_paintable(Option::<&gdk::Texture>::None);
                }
                TrackSource::YouTube { .. } => {
                    badge.set_text("STREAM");
                    if let Some(url) = track.cover_url.clone() {
                        let img_clone = img_actual.clone();
                        let img_side_clone = img_side.clone();
                        glib::spawn_future_local(async move {
                            if let Some(tex) = descargar_textura(url).await {
                                img_clone.set_paintable(Some(&tex));
                                img_side_clone.set_paintable(Some(&tex));
                            }
                        });
                    }
                }
            }

            player.set_state(gstreamer::State::Null).ok();
            if let Ok(mut guard) = proceso_ytdlp.lock() {
                if let Some(mut child) = guard.take() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }

            match track.source {
                TrackSource::Local { uri, .. } => {
                    player.set_property("uri", &uri);
                    player.set_state(gstreamer::State::Playing).ok();
                }
                TrackSource::YouTube { video_id } => {
                    let url_youtube = format!("https://youtube.com/watch?v={}", video_id);

                    let mut cmd = Command::new("yt-dlp");
                    cmd.args([
                        "-f",
                        "bestaudio",
                        "--no-playlist",
                        "-q",
                        "-o",
                        "-",
                        &url_youtube,
                    ])
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null());

                    if let Ok(mut child) = cmd.spawn() {
                        if let Some(stdout) = child.stdout.take() {
                            let fd = stdout.into_raw_fd();
                            let uri = format!("fd://{}", fd);
                            player.set_property("uri", &uri);
                            player.set_state(gstreamer::State::Playing).ok();
                        }
                        if let Ok(mut guard) = proceso_ytdlp.lock() {
                            *guard = Some(child);
                        }
                    }
                }
            }
        })
    };

    // Actualizar UI de la cola lateral derecha
    let refrescar_cola_ui = {
        let state = state.clone();
        let lista_cola = lista_cola.clone();
        
        Rc::new(move || {
            while let Some(child) = lista_cola.first_child() {
                lista_cola.remove(&child);
            }
            let st = state.borrow();
            for (idx, item) in st.cola.iter().enumerate() {
                let row_box = gtk4::Box::builder()
                    .orientation(gtk4::Orientation::Vertical)
                    .spacing(2)
                    .margin_top(6)
                    .margin_bottom(6)
                    .margin_start(4)
                    .margin_end(4)
                    .build();

                let prefijo = if st.indice_actual == Some(idx) {
                    "▶ "
                } else {
                    ""
                };
                let t = gtk4::Label::builder()
                    .label(format!("{}{}", prefijo, item.titulo))
                    .xalign(0.0)
                    .ellipsize(gtk4::pango::EllipsizeMode::End)
                    .build();
                let a = gtk4::Label::builder()
                    .label(&item.artista)
                    .xalign(0.0)
                    .css_classes(vec!["subtitle-dim"])
                    .ellipsize(gtk4::pango::EllipsizeMode::End)
                    .build();

                row_box.append(&t);
                row_box.append(&a);
                lista_cola.append(&row_box);
            }
        })
    };

    // Limpiar cola
    let state_clear = state.clone();
    let cui_clear = refrescar_cola_ui.clone();
    btn_limpiar_cola.connect_clicked(move |_| {
        let mut st = state_clear.borrow_mut();
        st.cola.clear();
        st.indice_actual = None;
        drop(st);
        cui_clear();
    });

    // Buscar canciones en YouTube Music
    let rp_busqueda = rp.clone();
    let lista_clone = lista_resultados.clone();
    let lbl_seccion_clone = lbl_seccion.clone();
    let lbl_sub_clone = lbl_subtitulo.clone();
    let state_search = state.clone();
    let repro_search = reproducir_track.clone();
    let cola_ui_search = refrescar_cola_ui.clone();
    let stack_search = main_stack.clone();
    let btn_v_search = btn_ver_video.clone();

    entrada_busqueda.connect_activate(move |entry| {
        let query = entry.text().to_string();
        if query.trim().is_empty() {
            return;
        }

        btn_v_search.set_active(false);
        stack_search.set_visible_child_name("lista");
        lbl_seccion_clone.set_text(&format!("Resultados para «{}»", query));
        lbl_sub_clone.set_text("Pistas en línea desde YouTube Music");

        let rp_inner = rp_busqueda.clone();
        let lista_ui = lista_clone.clone();
        let state_inner = state_search.clone();
        let repro_inner = repro_search.clone();
        let cola_ui_inner = cola_ui_search.clone();

        glib::spawn_future_local(async move {
            let resultado = runtime()
                .spawn(async move { rp_inner.query().music_search_tracks(&query).await })
                .await;

            if let Ok(Ok(res)) = resultado {
                while let Some(child) = lista_ui.first_child() {
                    lista_ui.remove(&child);
                }

                for track in res.items.items {
                    let artista = track
                        .artists
                        .first()
                        .map(|a| a.name.clone())
                        .unwrap_or_else(|| "Desconocido".to_string());

                    let cover_url = track.cover.first().map(|c| c.url.clone());

                    let info = TrackInfo {
                        source: TrackSource::YouTube { video_id: track.id },
                        titulo: track.name,
                        artista,
                        cover_url: cover_url.clone(),
                        duracion_secs: track.duration.map(|d| d as u64),
                    };

                    let fila_box = gtk4::Box::builder()
                        .orientation(gtk4::Orientation::Horizontal)
                        .spacing(12)
                        .margin_top(4)
                        .margin_bottom(4)
                        .css_classes(vec!["card-surface"])
                        .build();

                    let img = gtk4::Picture::builder()
                        .width_request(48)
                        .height_request(48)
                        .css_classes(vec!["cover-art"])
                        .build();

                    if let Some(url) = cover_url {
                        let img_c = img.clone();
                        glib::spawn_future_local(async move {
                            if let Some(tex) = descargar_textura(url).await {
                                img_c.set_paintable(Some(&tex));
                            }
                        });
                    }

                    let textos = gtk4::Box::builder()
                        .orientation(gtk4::Orientation::Vertical)
                        .spacing(2)
                        .hexpand(true)
                        .valign(gtk4::Align::Center)
                        .build();

                    let lbl_t = gtk4::Label::builder()
                        .label(&info.titulo)
                        .xalign(0.0)
                        .ellipsize(gtk4::pango::EllipsizeMode::End)
                        .build();

                    let lbl_a = gtk4::Label::builder()
                        .label(&info.artista)
                        .xalign(0.0)
                        .css_classes(vec!["subtitle-dim"])
                        .ellipsize(gtk4::pango::EllipsizeMode::End)
                        .build();

                    textos.append(&lbl_t);
                    textos.append(&lbl_a);

                    let btn_add_cola = gtk4::Button::builder()
                        .icon_name("list-add-symbolic")
                        .tooltip_text("Agregar a la cola")
                        .valign(gtk4::Align::Center)
                        .css_classes(vec!["control-btn"])
                        .build();

                    let info_cola = info.clone();
                    let st_cola = state_inner.clone();
                    let cui_cola = cola_ui_inner.clone();
                    btn_add_cola.connect_clicked(move |_| {
                        st_cola.borrow_mut().cola.push(info_cola.clone());
                        cui_cola();
                    });

                    fila_box.append(&img);
                    fila_box.append(&textos);
                    fila_box.append(&btn_add_cola);

                    let row = gtk4::ListBoxRow::builder().child(&fila_box).build();

                    let info_play = info.clone();
                    let st_play = state_inner.clone();
                    let rep_play = repro_inner.clone();
                    let cui_play = cola_ui_inner.clone();

                    let gesture = gtk4::GestureClick::new();
                    gesture.connect_released(move |_, _, _, _| {
                        let mut st = st_play.borrow_mut();
                        st.cola.push(info_play.clone());
                        let idx = st.cola.len() - 1;
                        st.indice_actual = Some(idx);
                        drop(st);
                        cui_play();
                        rep_play(info_play.clone());
                    });
                    fila_box.add_controller(gesture);

                    lista_ui.append(&row);
                }
            }
        });
    });

    // Cargar música local
    let lista_local = lista_resultados.clone();
    let lbl_seccion_local = lbl_seccion.clone();
    let lbl_sub_local = lbl_subtitulo.clone();
    let lbl_stats_local = lbl_stats.clone();
    let state_local = state.clone();
    let repro_local = reproducir_track.clone();
    let cola_ui_local = refrescar_cola_ui.clone();
    let stack_local = main_stack.clone();
    let btn_v_local = btn_ver_video.clone();

    let cargar_local = Rc::new(move || {
        btn_v_local.set_active(false);
        stack_local.set_visible_child_name("lista");
        lbl_seccion_local.set_text("Música Local");
        lbl_sub_local.set_text("Escaneando tu carpeta de música...");

        let lista_ui = lista_local.clone();
        let lbl_sub_c = lbl_sub_local.clone();
        let lbl_st_c = lbl_stats_local.clone();
        let state_inner = state_local.clone();
        let repro_inner = repro_local.clone();
        let cola_ui_inner = cola_ui_local.clone();

        glib::spawn_future_local(async move {
            let dir = local::default_music_dir();
            let tracks = runtime()
                .spawn_blocking(move || {
                    dir.map(|p| local::scan_music_folder(&p))
                        .unwrap_or_default()
                })
                .await
                .unwrap_or_default();

            lbl_st_c.set_text(&format!("{} pistas locales", tracks.len()));
            lbl_sub_c.set_text(&format!(
                "{} canciones encontradas en tu equipo",
                tracks.len()
            ));

            while let Some(child) = lista_ui.first_child() {
                lista_ui.remove(&child);
            }

            if tracks.is_empty() {
                let vacio = gtk4::Label::builder()
                    .label("No se encontraron canciones en tu carpeta de Música.")
                    .css_classes(vec!["subtitle-dim"])
                    .margin_top(24)
                    .build();
                lista_ui.append(&vacio);
                return;
            }

            for track in tracks {
                let info = TrackInfo {
                    source: TrackSource::Local {
                        uri: track.gstreamer_uri().unwrap_or_default(),
                        cover_bytes: track.cover_bytes.clone(),
                    },
                    titulo: track.title,
                    artista: track.artist,
                    cover_url: None,
                    duracion_secs: track.duration_secs,
                };

                let fila_box = gtk4::Box::builder()
                    .orientation(gtk4::Orientation::Horizontal)
                    .spacing(12)
                    .margin_top(4)
                    .margin_bottom(4)
                    .css_classes(vec!["card-surface"])
                    .build();

                let img = gtk4::Picture::builder()
                    .width_request(48)
                    .height_request(48)
                    .css_classes(vec!["cover-art"])
                    .build();

                if let Some(bytes) = track.cover_bytes {
                    let glib_bytes = glib::Bytes::from(&bytes);
                    if let Ok(tex) = gdk::Texture::from_bytes(&glib_bytes) {
                        img.set_paintable(Some(&tex));
                    }
                }

                let textos = gtk4::Box::builder()
                    .orientation(gtk4::Orientation::Vertical)
                    .spacing(2)
                    .hexpand(true)
                    .valign(gtk4::Align::Center)
                    .build();

                let lbl_t = gtk4::Label::builder()
                    .label(&info.titulo)
                    .xalign(0.0)
                    .ellipsize(gtk4::pango::EllipsizeMode::End)
                    .build();

                let lbl_a = gtk4::Label::builder()
                    .label(&info.artista)
                    .xalign(0.0)
                    .css_classes(vec!["subtitle-dim"])
                    .ellipsize(gtk4::pango::EllipsizeMode::End)
                    .build();

                textos.append(&lbl_t);
                textos.append(&lbl_a);

                let btn_add_cola = gtk4::Button::builder()
                    .icon_name("list-add-symbolic")
                    .tooltip_text("Agregar a la cola")
                    .valign(gtk4::Align::Center)
                    .css_classes(vec!["control-btn"])
                    .build();

                let info_cola = info.clone();
                let st_cola = state_inner.clone();
                let cui_cola = cola_ui_inner.clone();
                btn_add_cola.connect_clicked(move |_| {
                    st_cola.borrow_mut().cola.push(info_cola.clone());
                    cui_cola();
                });

                fila_box.append(&img);
                fila_box.append(&textos);
                fila_box.append(&btn_add_cola);

                let row = gtk4::ListBoxRow::builder().child(&fila_box).build();

                let info_play = info.clone();
                let st_play = state_inner.clone();
                let rep_play = repro_inner.clone();
                let cui_play = cola_ui_inner.clone();

                let gesture = gtk4::GestureClick::new();
                gesture.connect_released(move |_, _, _, _| {
                    let mut st = st_play.borrow_mut();
                    st.cola.push(info_play.clone());
                    let idx = st.cola.len() - 1;
                    st.indice_actual = Some(idx);
                    drop(st);
                    cui_play();
                    rep_play(info_play.clone());
                });
                fila_box.add_controller(gesture);

                lista_ui.append(&row);
            }
        });
    });

    let cl_btn = cargar_local.clone();
    btn_local.connect_clicked(move |_| cl_btn());

    let cl_chip = cargar_local.clone();
    chip_local.connect_toggled(move |c| {
        if c.is_active() {
            cl_chip();
        }
    });

    // Botón Play / Pausa
    let player_pause = player.clone();
    let btn_play_clone = btn_play.clone();
    btn_play.connect_clicked(move |_| {
        let (_, estado, _) = player_pause.state(gstreamer::ClockTime::ZERO);
        if estado == gstreamer::State::Playing {
            player_pause.set_state(gstreamer::State::Paused).ok();
            btn_play_clone.set_icon_name("media-playback-start-symbolic");
        } else {
            player_pause.set_state(gstreamer::State::Playing).ok();
            btn_play_clone.set_icon_name("media-playback-pause-symbolic");
        }
    });

    // Botón Siguiente
    let state_next = state.clone();
    let repro_next = reproducir_track.clone();
    let cui_next = refrescar_cola_ui.clone();
    btn_next.connect_clicked(move |_| {
        let mut st = state_next.borrow_mut();
        let siguiente = st.indice_actual.and_then(|idx| {
            st.cola.get(idx + 1).cloned().inspect(|_| {
                st.indice_actual = Some(idx + 1);
            })
        });
        drop(st);
        if let Some(track) = siguiente {
            cui_next();
            repro_next(track);
        }
    });

    // Botón Anterior
    let state_prev = state.clone();
    let repro_prev = reproducir_track.clone();
    let cui_prev = refrescar_cola_ui.clone();
    btn_prev.connect_clicked(move |_| {
        let mut st = state_prev.borrow_mut();
        let anterior = st.indice_actual.filter(|&idx| idx > 0).and_then(|idx| {
            st.cola.get(idx - 1).cloned().inspect(|_| {
                st.indice_actual = Some(idx - 1);
            })
        });
        drop(st);
        if let Some(track) = anterior {
            cui_prev();
            repro_prev(track);
        }
    });

    // Control de volumen
    let player_vol = player.clone();
    slider_vol.connect_value_changed(move |scale| {
        player_vol.set_property("volume", scale.value());
    });

    // Actualizador de tiempo y barra de progreso cada 500ms
    // Actualizador de tiempo y barra de progreso cada 500ms
    let player_timer = player.clone();
    let state_timer = state.clone();
    let barra_timer = barra_progreso.clone();
    let lbl_act_timer = lbl_tiempo_actual.clone();
    let lbl_tot_timer = lbl_tiempo_total.clone();
    glib::timeout_add_local(std::time::Duration::from_millis(500), move || {
        if let Some(p) = player_timer.query_position::<gstreamer::ClockTime>() {
            let pos_secs = p.seconds();
            lbl_act_timer.set_text(&formatear_tiempo(pos_secs));

            let dur_secs = player_timer
                .query_duration::<gstreamer::ClockTime>()
                .map(|d| d.seconds())
                .filter(|&s| s > 0)
                .or_else(|| state_timer.borrow().duracion_actual);

            if let Some(d) = dur_secs {
                if d > 0 {
                    lbl_tot_timer.set_text(&formatear_tiempo(d));
                    barra_timer.set_range(0.0, d as f64);
                    barra_timer.set_value((pos_secs.min(d)) as f64);
                }
            }
        }
        glib::ControlFlow::Continue
    });

    // Limpiar proceso al cerrar
    let proceso_cierre = proceso_ytdlp.clone();
    ventana.connect_close_request(move |_| {
        if let Ok(mut guard) = proceso_cierre.lock() {
            if let Some(mut child) = guard.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
        glib::Propagation::Proceed
    });

    // Avance automático al terminar la canción (End Of Stream)
    // Avance automático al terminar la canción (End Of Stream) + Auto-Radio
    let bus = player.bus().unwrap();
    let state_eos = state.clone();
    let repro_eos = reproducir_track.clone();
    let cui_eos = refrescar_cola_ui.clone();
    let rp_eos = rp.clone(); // <--- Clonamos RustyPipe aquí

    let bus_watch = bus
        .add_watch_local(move |_, msg| {
            if let gstreamer::MessageView::Eos(_) = msg.view() {
                let mut st = state_eos.borrow_mut();
                let siguiente = st.indice_actual.and_then(|idx| {
                    st.cola.get(idx + 1).cloned().inspect(|_| {
                        st.indice_actual = Some(idx + 1);
                    })
                });
                drop(st);

                if let Some(track) = siguiente {
                    cui_eos();
                    repro_eos(track);
                } else {
                    // Si se acabó la cola, busca 5 canciones del último artista
                    let artista_seed = state_eos
                        .borrow()
                        .cola
                        .last()
                        .map(|t| t.artista.clone())
                        .unwrap_or_else(|| "music mix".to_string());

                    let rp_inner = rp_eos.clone();
                    let st_inner = state_eos.clone();
                    let cui_inner = cui_eos.clone();
                    let rep_inner = repro_eos.clone();

                    glib::spawn_future_local(async move {
                        let nuevas = obtener_sugerencias(rp_inner, artista_seed).await;
                        if let Some(primera) = nuevas.first().cloned() {
                            let mut st = st_inner.borrow_mut();
                            let nuevo_idx = st.cola.len();
                            st.cola.extend(nuevas.into_iter().take(5));
                            st.indice_actual = Some(nuevo_idx);
                            drop(st);
                            cui_inner();
                            rep_inner(primera);
                        }
                    });
                }
            }
            glib::ControlFlow::Continue
        })
        .expect("No se pudo registrar bus watch");
    std::mem::forget(bus_watch);

    // Cargar sugerencias iniciales al abrir la app
    {
        let rp_init = rp.clone();
        let lista_ui = lista_resultados.clone();
        let lbl_sec = lbl_seccion.clone();
        let lbl_sub = lbl_subtitulo.clone();
        let state_inner = state.clone();
        let repro_inner = reproducir_track.clone();
        let cola_ui_inner = refrescar_cola_ui.clone();

        glib::spawn_future_local(async move {
            lbl_sec.set_text("Inicio y recomendaciones");
            lbl_sub.set_text("Sugerencias cargadas para ti");

            let sugeridas = obtener_sugerencias(rp_init, "music mix hits".to_string()).await;

            while let Some(child) = lista_ui.first_child() {
                lista_ui.remove(&child);
            }

            for info in sugeridas {
                let fila_box = gtk4::Box::builder()
                    .orientation(gtk4::Orientation::Horizontal)
                    .spacing(12)
                    .margin_top(4)
                    .margin_bottom(4)
                    .css_classes(vec!["card-surface"])
                    .build();

                let img = gtk4::Picture::builder()
                    .width_request(48)
                    .height_request(48)
                    .css_classes(vec!["cover-art"])
                    .build();

                if let Some(url) = info.cover_url.clone() {
                    let img_c = img.clone();
                    glib::spawn_future_local(async move {
                        if let Some(tex) = descargar_textura(url).await {
                            img_c.set_paintable(Some(&tex));
                        }
                    });
                }

                let textos = gtk4::Box::builder()
                    .orientation(gtk4::Orientation::Vertical)
                    .spacing(2)
                    .hexpand(true)
                    .valign(gtk4::Align::Center)
                    .build();

                let lbl_t = gtk4::Label::builder()
                    .label(&info.titulo)
                    .xalign(0.0)
                    .ellipsize(gtk4::pango::EllipsizeMode::End)
                    .build();

                let lbl_a = gtk4::Label::builder()
                    .label(&info.artista)
                    .xalign(0.0)
                    .css_classes(vec!["subtitle-dim"])
                    .ellipsize(gtk4::pango::EllipsizeMode::End)
                    .build();

                textos.append(&lbl_t);
                textos.append(&lbl_a);

                let btn_add_cola = gtk4::Button::builder()
                    .icon_name("list-add-symbolic")
                    .tooltip_text("Agregar a la cola")
                    .valign(gtk4::Align::Center)
                    .css_classes(vec!["control-btn"])
                    .build();

                let info_cola = info.clone();
                let st_cola = state_inner.clone();
                let cui_cola = cola_ui_inner.clone();
                btn_add_cola.connect_clicked(move |_| {
                    st_cola.borrow_mut().cola.push(info_cola.clone());
                    cui_cola();
                });

                fila_box.append(&img);
                fila_box.append(&textos);
                fila_box.append(&btn_add_cola);

                let row = gtk4::ListBoxRow::builder().child(&fila_box).build();

                let info_play = info.clone();
                let st_play = state_inner.clone();
                let rep_play = repro_inner.clone();
                let cui_play = cola_ui_inner.clone();

                let gesture = gtk4::GestureClick::new();
                gesture.connect_released(move |_, _, _, _| {
                    let mut st = st_play.borrow_mut();
                    st.cola.push(info_play.clone());
                    let idx = st.cola.len() - 1;
                    st.indice_actual = Some(idx);
                    drop(st);
                    cui_play();
                    rep_play(info_play.clone());
                });
                fila_box.add_controller(gesture);

                lista_ui.append(&row);
            }
        });
    }
    ventana.present();
}
