use gtk4::gdk;
use gtk4::glib;
use gtk4::prelude::*;
use gstreamer::prelude::*;
use libadwaita as adw;
use rustypipe::client::RustyPipe;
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
    YouTube { video_id: String },
    Local { uri: String, cover_bytes: Option<Vec<u8>> },
}

#[derive(Clone, Debug)]
struct TrackInfo {
    source: TrackSource,
    titulo: String,
    artista: String,
    cover_url: Option<String>,
}

struct AppState {
    cola: Vec<TrackInfo>,
    indice_actual: Option<usize>,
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

fn main() {
    gstreamer::init().expect("No se pudo inicializar GStreamer");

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
    }));

    // --- BARRA SUPERIOR ESTILO APPLE MUSIC ---
    let topbar = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(16)
        .css_classes(vec!["topbar-player"])
        .build();

    // Controles izquierda (Anterior, Play/Pausa, Siguiente)
    let controles_box = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(6)
        .valign(gtk4::Align::Center)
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

    // Cápsula central Now Playing
    let capsula = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(12)
        .hexpand(true)
        .halign(gtk4::Align::Center)
        .width_request(420)
        .css_classes(vec!["now-playing-capsule"])
        .build();

    let img_actual = gtk4::Picture::builder()
        .width_request(42)
        .height_request(42)
        .css_classes(vec!["cover-art"])
        .build();

    let info_centro = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(2)
        .hexpand(true)
        .valign(gtk4::Align::Center)
        .build();

    let lbl_titulo_actual = gtk4::Label::builder()
        .label("Sin reproducción")
        .xalign(0.0)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .build();

    let lbl_artista_actual = gtk4::Label::builder()
        .label("Busca una canción para empezar")
        .xalign(0.0)
        .css_classes(vec!["subtitle-dim"])
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .build();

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

    info_centro.append(&lbl_titulo_actual);
    info_centro.append(&lbl_artista_actual);
    info_centro.append(&progreso_box);

    capsula.append(&img_actual);
    capsula.append(&info_centro);

    // Control de volumen derecha
    let vol_box = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(6)
        .valign(gtk4::Align::Center)
        .build();

    let icon_vol = gtk4::Image::from_icon_name("audio-volume-high-symbolic");
    let slider_vol = gtk4::Scale::with_range(gtk4::Orientation::Horizontal, 0.0, 1.0, 0.05);
    slider_vol.set_value(0.8);
    slider_vol.set_width_request(90);
    slider_vol.set_draw_value(false);
    player.set_property("volume", 0.8f64);

    vol_box.append(&icon_vol);
    vol_box.append(&slider_vol);

    topbar.append(&controles_box);
    topbar.append(&capsula);
    topbar.append(&vol_box);

    // --- BARRA LATERAL IZQUIERDA (SIDEBAR) ---
    let sidebar = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(14)
        .width_request(230)
        .margin_top(16)
        .margin_bottom(16)
        .margin_start(12)
        .margin_end(12)
        .css_classes(vec!["sidebar"])
        .build();

    let logo_lbl = gtk4::Label::builder()
        .label(" Music Mint")
        .xalign(0.0)
        .css_classes(vec!["title-section"])
        .build();

    let entrada_busqueda = gtk4::SearchEntry::builder()
        .placeholder_text("Buscar artistas, canciones...")
        .build();

    let btn_local = gtk4::Button::builder()
        .label("Música Local")
        .icon_name("folder-music-symbolic")
        .css_classes(vec!["control-btn"])
        .halign(gtk4::Align::Fill)
        .build();

    let cola_header_box = gtk4::Label::builder()
        .label("A CONTINUACIÓN")
        .xalign(0.0)
        .margin_top(12)
        .css_classes(vec!["subtitle-dim"])
        .build();

    let lista_cola = gtk4::ListBox::builder()
        .selection_mode(gtk4::SelectionMode::None)
        .build();

    let scroll_cola = gtk4::ScrolledWindow::builder()
        .vexpand(true)
        .child(&lista_cola)
        .build();

    sidebar.append(&logo_lbl);
    sidebar.append(&entrada_busqueda);
    sidebar.append(&btn_local);
    sidebar.append(&cola_header_box);
    sidebar.append(&scroll_cola);

    // --- ÁREA PRINCIPAL DE RESULTADOS ---
    let main_area = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(12)
        .margin_top(20)
        .margin_bottom(20)
        .margin_start(24)
        .margin_end(24)
        .build();

    let lbl_seccion = gtk4::Label::builder()
        .label("Explorar Música")
        .xalign(0.0)
        .css_classes(vec!["title-section"])
        .build();

    let lista_resultados = gtk4::ListBox::builder()
        .selection_mode(gtk4::SelectionMode::Single)
        .activate_on_single_click(true)
        .build();

    let scroll_resultados = gtk4::ScrolledWindow::builder()
        .vexpand(true)
        .child(&lista_resultados)
        .build();

    main_area.append(&lbl_seccion);
    main_area.append(&scroll_resultados);

    let paned = gtk4::Paned::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .start_child(&sidebar)
        .end_child(&main_area)
        .position(240)
        .vexpand(true)
        .build();

    // Contenedor raíz con HeaderBar nativo
    let header = adw::HeaderBar::new();
    let root_box = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    root_box.append(&header);
    root_box.append(&topbar);
    root_box.append(&paned);

    let ventana = adw::ApplicationWindow::builder()
        .application(app)
        .title("Music Mint")
        .default_width(920)
        .default_height(640)
        .content(&root_box)
        .build();

        // Función auxiliar para reproducir un TrackInfo
    let reproducir_track: Rc<dyn Fn(TrackInfo)> = {
        let player = player.clone();
        let proceso_ytdlp = proceso_ytdlp.clone();
        let lbl_titulo = lbl_titulo_actual.clone();
        let lbl_artista = lbl_artista_actual.clone();
        let img_actual = img_actual.clone();
        let btn_play = btn_play.clone();

        Rc::new(move |track: TrackInfo| {
            lbl_titulo.set_text(&track.titulo);
            lbl_artista.set_text(&track.artista);
            btn_play.set_icon_name("media-playback-pause-symbolic");

            match &track.source {
                TrackSource::Local { cover_bytes: Some(bytes), .. } => {
                    let glib_bytes = glib::Bytes::from(bytes.as_slice());
                    if let Ok(tex) = gdk::Texture::from_bytes(&glib_bytes) {
                        img_actual.set_paintable(Some(&tex));
                    } else {
                        img_actual.set_paintable(Option::<&gdk::Texture>::None);
                    }
                }
                TrackSource::Local { cover_bytes: None, .. } => {
                    img_actual.set_paintable(Option::<&gdk::Texture>::None);
                }
                TrackSource::YouTube { .. } => {
                    if let Some(url) = track.cover_url.clone() {
                        let img_clone = img_actual.clone();
                        glib::spawn_future_local(async move {
                            if let Some(tex) = descargar_textura(url).await {
                                img_clone.set_paintable(Some(&tex));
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

    // Actualizar UI de la cola lateral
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
                    .margin_top(4)
                    .margin_bottom(4)
                    .build();

                let prefijo = if st.indice_actual == Some(idx) { "▶ " } else { "" };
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

    // Buscar canciones
    let rp_busqueda = rp.clone();
    let lista_clone = lista_resultados.clone();
    let lbl_seccion_clone = lbl_seccion.clone();
    let state_search = state.clone();
    let repro_search = reproducir_track.clone();
    let cola_ui_search = refrescar_cola_ui.clone();

    entrada_busqueda.connect_activate(move |entry| {
        let query = entry.text().to_string();
        if query.trim().is_empty() {
            return;
        }

        lbl_seccion_clone.set_text(&format!("Resultados para «{}»", query));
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
                        cover_url: cover_url.clone()
                    };

                    let fila_box = gtk4::Box::builder()
                        .orientation(gtk4::Orientation::Horizontal)
                        .spacing(12)
                        .css_classes(vec!["track-row"])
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
    let state_local = state.clone();
    let repro_local = reproducir_track.clone();
    let cola_ui_local = refrescar_cola_ui.clone();

    btn_local.connect_clicked(move |_| {
        lbl_seccion_local.set_text("Música Local");
        let lista_ui = lista_local.clone();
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
                };

                let fila_box = gtk4::Box::builder()
                    .orientation(gtk4::Orientation::Horizontal)
                    .spacing(12)
                    .css_classes(vec!["track-row"])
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
    let player_timer = player.clone();
    let barra_timer = barra_progreso.clone();
    let lbl_act_timer = lbl_tiempo_actual.clone();
    let lbl_tot_timer = lbl_tiempo_total.clone();
    glib::timeout_add_local(std::time::Duration::from_millis(500), move || {
        let pos: Option<gstreamer::ClockTime> = player_timer.query_position();
        let dur: Option<gstreamer::ClockTime> = player_timer.query_duration();
        if let (Some(p), Some(d)) = (pos, dur) {
            let pos_secs = p.seconds();
            let dur_secs = d.seconds();
            if dur_secs > 0 {
                lbl_act_timer.set_text(&formatear_tiempo(pos_secs));
                lbl_tot_timer.set_text(&formatear_tiempo(dur_secs));
                barra_timer.set_range(0.0, dur_secs as f64);
                barra_timer.set_value(pos_secs as f64);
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
    let bus = player.bus().unwrap();
    let state_eos = state.clone();
    let repro_eos = reproducir_track.clone();
    let cui_eos = refrescar_cola_ui.clone();
    let btn_play_eos = btn_play.clone();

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
                    // Si no hay más canciones en la cola, restaurar icono de Play
                    btn_play_eos.set_icon_name("media-playback-start-symbolic");
                }
            }
            glib::ControlFlow::Continue
        })
        .expect("No se pudo registrar bus watch");
    std::mem::forget(bus_watch);

    ventana.present();
}
