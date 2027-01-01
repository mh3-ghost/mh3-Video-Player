//! Interface languages.
//!
//! Every label is written once in English at the call site and looked up here,
//! so a missing translation simply falls back to English instead of breaking a
//! screen. Persian labels go through [`text::for_display`] because egui has no
//! shaping or bidi pass of its own.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;

use crate::utils::text;

/// The languages offered in the View menu.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Language {
    #[default]
    English,
    Persian,
    German,
    Spanish,
}

impl Language {
    pub const ALL: [Language; 4] = [
        Language::English,
        Language::Persian,
        Language::German,
        Language::Spanish,
    ];

    /// Shown in the picker as the language names itself.
    pub fn native(self) -> &'static str {
        match self {
            Language::English => "English",
            Language::Persian => "فارسی",
            Language::German => "Deutsch",
            Language::Spanish => "Español",
        }
    }

    /// The same name, shaped for drawing. The picker lists every language's own
    /// name whatever the interface language is, so `فارسی` has to go through the
    /// shaping pass even when the rest of the window is English.
    pub fn native_shaped(self) -> String {
        text::for_ui(self.native())
    }

    /// Value stored in `settings.txt`.
    pub fn tag(self) -> &'static str {
        match self {
            Language::English => "en",
            Language::Persian => "fa",
            Language::German => "de",
            Language::Spanish => "es",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        let value = value.trim();
        Self::ALL
            .into_iter()
            .find(|language| language.tag().eq_ignore_ascii_case(value))
    }

    fn column(self) -> usize {
        match self {
            Language::English => 0,
            Language::Persian => 1,
            Language::German => 2,
            Language::Spanish => 3,
        }
    }
}

static CURRENT: AtomicUsize = AtomicUsize::new(0);

pub fn set(language: Language) {
    CURRENT.store(language.column(), Ordering::Relaxed);
}

pub fn current() -> Language {
    Language::ALL[CURRENT.load(Ordering::Relaxed)]
}

/// Whether the interface reads right to left, which is what decides where a
/// label sits inside its widget.
pub fn rtl() -> bool {
    current() == Language::Persian
}

/// The label in the current language, still in logical order: no shaping, no
/// bidi pass. Use it when the text is drawn by something that shapes itself, or
/// feed it to [`fill`].
pub fn raw(label: &str) -> &str {
    if current() == Language::English {
        return label;
    }
    match index_of(label) {
        Some(index) => {
            let text = TABLE[index].1[current().column()];
            if text.is_empty() {
                label
            } else {
                text
            }
        }
        None => label,
    }
}

/// Translate an interface label. Unknown labels and the English language return
/// the label unchanged.
pub fn t(label: &str) -> String {
    let text = raw(label);
    if text.is_empty() {
        return String::new();
    }
    if current() == Language::Persian {
        text::for_ui(text)
    } else {
        text.to_string()
    }
}

/// Fill the `{}` placeholders of a translated template without shaping, for
/// call sites that run [`crate::utils::text::for_ui`] on the finished line.
pub fn raw_fill(template: &str, args: &[&str]) -> String {
    let text = raw(template);
    let mut out = String::with_capacity(text.len() + 24);
    for (index, part) in text.split("{}").enumerate() {
        if index > 0 {
            match args.get(index - 1) {
                Some(value) => out.push_str(value),
                None => out.push_str("{}"),
            }
        }
        out.push_str(part);
    }
    out
}

/// Fill the `{}` placeholders of a translated template.
///
/// The lookup happens on the English template, the arguments go in while the
/// line is still in logical order, and only the finished line is shaped. Shaping
/// a template that already carries `{}` would reorder the braces and shape the
/// arguments twice, which comes out as a reversed, broken line.
pub fn fill(template: &str, args: &[&str]) -> String {
    let out = raw_fill(template, args);
    if current() == Language::Persian {
        text::for_ui(&out)
    } else {
        out
    }
}

fn index_of(label: &str) -> Option<usize> {
    static INDEX: OnceLock<HashMap<&'static str, usize>> = OnceLock::new();
    let map = INDEX.get_or_init(|| {
        TABLE
            .iter()
            .enumerate()
            .map(|(index, (key, _))| (*key, index))
            .collect()
    });
    map.get(label).copied()
}

/// `tr!("File")` — the label in the current language.
#[macro_export]
macro_rules! tr {
    ($label:expr) => {
        $crate::utils::i18n::t($label)
    };
    ($label:expr,) => {
        $crate::utils::i18n::t($label)
    };
}

/// English key followed by Persian, German and Spanish labels.
const TABLE: &[(&str, [&str; 4])] = &[
    ("Play", ["Play", "پخش", "Wiedergabe", "Reproducir"]),
    ("Pause", ["Pause", "توقف موقت", "Pause", "Pausar"]),
    ("Looping", ["Looping", "در حال تکرار", "Wiederholung aktiv", "Repetición activa"]),
    ("Back 10s", ["Back 10s", "۱۰ ثانیه عقب", "10 s zurück", "Retroceder 10 s"]),
    ("Forward 10s", ["Forward 10s", "۱۰ ثانیه جلو", "10 s vorwärts", "Avanzar 10 s"]),
    ("Back to the full player", ["Back to the full player", "بازگشت به پخش‌کنندهٔ کامل", "Zurück zum vollständigen Player", "Volver al reproductor completo"]),
    ("Offset: {}%", ["Offset: {}%", "جابه‌جایی: {}٪", "Versatz: {}%", "Desplazamiento: {}%"]),
    ("File", ["File", "فایل", "Datei", "Archivo"]),
    (
        "Open...   Ctrl+O",
        [
            "Open...   Ctrl+O",
            "باز کردن…   Ctrl+O",
            "Öffnen...   Strg+O",
            "Abrir...   Ctrl+O",
        ],
    ),
    (
        "Open URL...",
        [
            "Open URL...",
            "باز کردن نشانی…",
            "URL öffnen...",
            "Abrir URL...",
        ],
    ),
    (
        "Add files to playlist...",
        [
            "Add files to playlist...",
            "افزودن فایل به فهرست پخش…",
            "Dateien zur Liste...",
            "Añadir archivos a la lista...",
        ],
    ),
    (
        "Save playlist...",
        [
            "Save playlist...",
            "ذخیره‌ی فهرست پخش…",
            "Liste speichern...",
            "Guardar lista...",
        ],
    ),
    (
        "Load playlist...",
        [
            "Load playlist...",
            "بارگذاری فهرست پخش…",
            "Liste laden...",
            "Cargar lista...",
        ],
    ),
    (
        "No recent files",
        [
            "No recent files",
            "فایل تازه‌ای نیست",
            "Keine letzten Dateien",
            "Sin archivos recientes",
        ],
    ),
    ("Recent", ["Recent", "اخیر", "Zuletzt", "Recientes"]),
    (
        "Previous file   PageUp",
        [
            "Previous file   PageUp",
            "فایل قبلی   PageUp",
            "Vorherige Datei   Bild↑",
            "Archivo anterior   RePág",
        ],
    ),
    (
        "Next file   PageDown",
        [
            "Next file   PageDown",
            "فایل بعدی   PageDown",
            "Nächste Datei   Bild↓",
            "Archivo siguiente   AvPág",
        ],
    ),
    (
        "Clear playlist",
        [
            "Clear playlist",
            "پاک کردن فهرست پخش",
            "Liste leeren",
            "Vaciar lista",
        ],
    ),
    ("Exit", ["Exit", "خروج", "Beenden", "Salir"]),
    (
        "Screenshots",
        ["Screenshots", "عکس‌های صفحه", "Screenshots", "Capturas"],
    ),
    (
        "Choose folder...",
        [
            "Choose folder...",
            "انتخاب پوشه…",
            "Ordner wählen...",
            "Elegir carpeta...",
        ],
    ),
    (
        "Save next to the video",
        [
            "Save next to the video",
            "ذخیره کنار ویدیو",
            "Neben dem Video speichern",
            "Guardar junto al vídeo",
        ],
    ),
    (
        "Playback",
        ["Playback", "پخش", "Wiedergabe", "Reproducción"],
    ),
    (
        "Subtitles",
        ["Subtitles", "زیرنویس", "Untertitel", "Subtítulos"],
    ),
    ("View", ["View", "نما", "Ansicht", "Ver"]),
    ("Video", ["Video", "ویدیو", "Video", "Vídeo"]),
    ("Audio", ["Audio", "صدا", "Audio", "Audio"]),
    (
        "Bookmarks window",
        [
            "Bookmarks window",
            "پنجرهٔ نشان‌ها",
            "Lesezeichenfenster",
            "Ventana de marcadores",
        ],
    ),
    ("Help", ["Help", "راهنما", "Hilfe", "Ayuda"]),
    (
        "Pause   Space",
        [
            "Pause   Space",
            "مکث   Space",
            "Pause   Leertaste",
            "Pausa   Espacio",
        ],
    ),
    (
        "Play   Space",
        [
            "Play   Space",
            "پخش   Space",
            "Abspielen   Leertaste",
            "Reproducir   Espacio",
        ],
    ),
    ("Stop", ["Stop", "توقف", "Stopp", "Detener"]),
    (
        "Loop   L",
        ["Loop   L", "تکرار   L", "Wiederholen   L", "Repetir   L"],
    ),
    (
        "A-B loop",
        ["A-B loop", "تکرار A-B", "A-B-Wiederholung", "Bucle A-B"],
    ),
    (
        "Set point A",
        [
            "Set point A",
            "تعیین نقطه A",
            "Punkt A setzen",
            "Fijar punto A",
        ],
    ),
    (
        "Set point B",
        [
            "Set point B",
            "تعیین نقطه B",
            "Punkt B setzen",
            "Fijar punto B",
        ],
    ),
    ("Clear", ["Clear", "پاک کردن", "Löschen", "Borrar"]),
    (
        "Reset",
        ["Reset", "بازنشانی", "Zurücksetzen", "Restablecer"],
    ),
    (
        "Audio delay",
        [
            "Audio delay",
            "تأخیر صدا",
            "Audioverzögerung",
            "Retardo de audio",
        ],
    ),
    (
        "Audio output",
        [
            "Audio output",
            "خروجی صدا",
            "Audioausgabe",
            "Salida de audio",
        ],
    ),
    (
        "Audio track",
        ["Audio track", "مسیر صدا", "Tonspur", "Pista de audio"],
    ),
    (
        "Audio tone",
        ["Audio tone", "رنگ صدا", "Klangfarbe", "Tono de audio"],
    ),
    (
        "Channel layout",
        [
            "Channel layout",
            "چیدمان کانال",
            "Kanalaufteilung",
            "Distribución de canales",
        ],
    ),
    ("Stereo", ["Stereo", "استریو", "Stereo", "Estéreo"]),
    ("Mono", ["Mono", "مونو", "Mono", "Mono"]),
    (
        "Swap left / right",
        [
            "Swap left / right",
            "جابه‌جایی چپ و راست",
            "Links/rechts tauschen",
            "Intercambiar izquierda/derecha",
        ],
    ),
    ("Left only", ["Left only", "فقط چپ", "Nur links", "Solo izquierda"]),
    ("Right only", ["Right only", "فقط راست", "Nur rechts", "Solo derecha"]),
    (
        "Audio channels: {}",
        [
            "Audio channels: {}",
            "کانال‌های صدا: {}",
            "Audiokanäle: {}",
            "Canales de audio: {}",
        ],
    ),
    (
        "Copy file path",
        [
            "Copy file path",
            "کپی مسیر فایل",
            "Dateipfad kopieren",
            "Copiar ruta del archivo",
        ],
    ),
    (
        "Copied path: {}",
        [
            "Copied path: {}",
            "مسیر کپی شد: {}",
            "Pfad kopiert: {}",
            "Ruta copiada: {}",
        ],
    ),
    (
        "System default",
        [
            "System default",
            "پیش‌فرض سیستم",
            "Systemstandard",
            "Predeterminado del sistema",
        ],
    ),
    (
        "Refresh devices",
        [
            "Refresh devices",
            "به‌روزرسانی دستگاه‌ها",
            "Geräte neu laden",
            "Actualizar dispositivos",
        ],
    ),
    (
        "No audio output is active",
        [
            "No audio output is active",
            "هیچ خروجی صدایی فعال نیست",
            "Keine Audioausgabe aktiv",
            "No hay salida de audio activa",
        ],
    ),
    (
        "Frame rate limit",
        [
            "Frame rate limit",
            "محدودیت نرخ فریم",
            "Bildratenlimit",
            "Límite de imágenes",
        ],
    ),
    ("Speed", ["Speed", "سرعت", "Geschwindigkeit", "Velocidad"]),
    (
        "Chapters   Ctrl+←/→",
        [
            "Chapters   Ctrl+←/→",
            "فصل‌ها   Ctrl+←/→",
            "Kapitel   Strg+←/→",
            "Capítulos   Ctrl+←/→",
        ],
    ),
    ("Chapters", ["Chapters", "فصل‌ها", "Kapitel", "Capítulos"]),
    (
        "Sleep timer",
        ["Sleep timer", "تایمر خواب", "Sleep-Timer", "Temporizador"],
    ),
    (
        "Subtitles on / off   V",
        [
            "Subtitles on / off   V",
            "روشن / خاموش زیرنویس   V",
            "Untertitel ein / aus   V",
            "Subtítulos sí / no   V",
        ],
    ),
    (
        "Load subtitles...",
        [
            "Load subtitles...",
            "بارگذاری زیرنویس…",
            "Untertitel laden...",
            "Cargar subtítulos...",
        ],
    ),
    (
        "Load second subtitles...",
        [
            "Load second subtitles...",
            "بارگذاری زیرنویس دوم…",
            "Zweite Untertitel...",
            "Segundos subtítulos...",
        ],
    ),
    (
        "Internal tracks",
        [
            "Internal tracks",
            "مسیرهای داخلی",
            "Interne Spuren",
            "Pistas internas",
        ],
    ),
    (
        "Appearance",
        ["Appearance", "ظاهر", "Darstellung", "Apariencia"],
    ),
    (
        "Appearance & themes...",
        [
            "Appearance & themes...",
            "ظاهر و تم‌ها…",
            "Darstellung & Themes...",
            "Apariencia y temas...",
        ],
    ),
    ("Theme", ["Theme", "تم", "Theme", "Tema"]),
    (
        "Reset appearance",
        [
            "Reset appearance",
            "بازنشانی ظاهر",
            "Darstellung zurücksetzen",
            "Restablecer apariencia",
        ],
    ),
    (
        "Accent color for the waveform, seek bar, volume and menus.",
        [
            "Accent color for the waveform, seek bar, volume and menus.",
            "رنگ تأکید برای موج صدا، نوار جست‌وجو، صدا و منوها.",
            "Akzentfarbe für Wellenform, Suchleiste, Lautstärke und Menüs.",
            "Color de acento para onda, barra, volumen y menús.",
        ],
    ),
    (
        "Text color",
        ["Text color", "رنگ متن", "Textfarbe", "Color del texto"],
    ),
    (
        "Click to pick a color",
        [
            "Click to pick a color",
            "برای انتخاب رنگ کلیک کنید",
            "Klick für eine Farbe",
            "Clic para elegir color",
        ],
    ),
    ("Custom", ["Custom", "سفارشی", "Eigene", "Personalizado"]),
    ("Size", ["Size", "اندازه", "Größe", "Tamaño"]),
    ("Position", ["Position", "جایگاه", "Position", "Posición"]),
    ("Timing", ["Timing", "زمان‌بندی", "Zeitpunkt", "Sincronía"]),
    (
        "Video fit",
        [
            "Video fit",
            "تناسب تصویر",
            "Bildanpassung",
            "Ajuste de vídeo",
        ],
    ),
    (
        "Rotation / Flip",
        [
            "Rotation / Flip",
            "چرخش / آینه",
            "Drehen / Spiegeln",
            "Girar / Voltear",
        ],
    ),
    (
        "Adjustments",
        ["Adjustments", "تنظیمات تصویر", "Anpassungen", "Ajustes"],
    ),
    ("Picture", ["Picture", "تصویر", "Bild", "Imagen"]),
    (
        "Playlist",
        ["Playlist", "فهرست پخش", "Wiedergabeliste", "Lista"],
    ),
    ("More", ["More", "بیشتر", "Mehr", "Más"]),
    (
        "Playback options",
        [
            "Playback options",
            "گزینه‌های پخش",
            "Wiedergabeoptionen",
            "Opciones",
        ],
    ),
    (
        "No chapters in this file",
        [
            "No chapters in this file",
            "این فایل فصل ندارد",
            "Keine Kapitel in dieser Datei",
            "Este archivo no tiene capítulos",
        ],
    ),
    (
        "Add bookmark",
        [
            "Add bookmark",
            "افزودن نشانک",
            "Lesezeichen setzen",
            "Añadir marcador",
        ],
    ),
    (
        "Add bookmark (current position)",
        [
            "Add bookmark (current position)",
            "افزودن نشانک (جای فعلی)",
            "Lesezeichen (aktuelle Stelle)",
            "Marcador (posición actual)",
        ],
    ),
    (
        "Clear bookmarks for this file",
        [
            "Clear bookmarks for this file",
            "پاک کردن نشانک‌های این فایل",
            "Lesezeichen dieser Datei löschen",
            "Borrar marcadores de este archivo",
        ],
    ),
    (
        "No bookmarks for this file.",
        [
            "No bookmarks for this file.",
            "این فایل نشانک ندارد.",
            "Keine Lesezeichen für diese Datei.",
            "Sin marcadores en este archivo.",
        ],
    ),
    ("Move up", ["Move up", "بالا", "Nach oben", "Subir"]),
    ("Move down", ["Move down", "پایین", "Nach unten", "Bajar"]),
    ("Remove", ["Remove", "حذف", "Entfernen", "Quitar"]),
    (
        "Add files...",
        [
            "Add files...",
            "افزودن فایل…",
            "Dateien hinzufügen...",
            "Añadir archivos...",
        ],
    ),
    (
        "Save...",
        ["Save...", "ذخیره…", "Speichern...", "Guardar..."],
    ),
    ("Load...", ["Load...", "بارگذاری…", "Laden...", "Cargar..."]),
    (
        "Clear all",
        ["Clear all", "پاک کردن همه", "Alles löschen", "Borrar todo"],
    ),
    (
        "Restore",
        ["Restore", "بازگرداندن", "Wiederherstellen", "Restaurar"],
    ),
    ("Open", ["Open", "باز کردن", "Öffnen", "Abrir"]),
    ("Cancel", ["Cancel", "لغو", "Abbrechen", "Cancelar"]),
    ("Close", ["Close", "بستن", "Schließen", "Cerrar"]),
    ("Go", ["Go", "برو", "Los", "Ir"]),
    (
        "Go to time…  (Ctrl+G)",
        [
            "Go to time…  (Ctrl+G)",
            "رفتن به زمان…  (Ctrl+G)",
            "Zu Zeit springen…  (Strg+G)",
            "Ir a tiempo…  (Ctrl+G)",
        ],
    ),
    (
        "Position (mm:ss or hh:mm:ss)",
        [
            "Position (mm:ss or hh:mm:ss)",
            "جایگاه (mm:ss یا hh:mm:ss)",
            "Position (mm:ss oder hh:mm:ss)",
            "Posición (mm:ss o hh:mm:ss)",
        ],
    ),
    (
        "Media URL:",
        [
            "Media URL:",
            "نشانی رسانه:",
            "Medien-URL:",
            "URL del medio:",
        ],
    ),
    (
        "No file open.",
        [
            "No file open.",
            "هیچ فایلی باز نیست.",
            "Keine Datei geöffnet.",
            "Ningún archivo abierto.",
        ],
    ),
    (
        "Open this file",
        [
            "Open this file",
            "باز کردن این فایل",
            "Diese Datei öffnen",
            "Abrir este archivo",
        ],
    ),
    (
        "Save frame as image   P",
        [
            "Save frame as image   P",
            "ذخیره‌ی فریم به‌صورت تصویر   P",
            "Bild speichern   P",
            "Guardar fotograma   P",
        ],
    ),
    (
        "Copy frame to clipboard   Ctrl+C",
        [
            "Copy frame to clipboard   Ctrl+C",
            "کپی تصویر در کلیپ‌بورد   Ctrl+C",
            "Bild in die Zwischenablage   Ctrl+C",
            "Copiar imagen al portapapeles   Ctrl+C",
        ],
    ),
    (
        "Burst: 10 frames every 2 s",
        [
            "Burst: 10 frames every 2 s",
            "عکس‌برداری پیاپی: ۱۰ فریم هر ۲ ثانیه",
            "Serie: 10 Bilder alle 2 s",
            "Ráfaga: 10 imágenes cada 2 s",
        ],
    ),
    (
        "Frame copied to the clipboard",
        [
            "Frame copied to the clipboard",
            "تصویر در کلیپ‌بورد کپی شد",
            "Bild in die Zwischenablage kopiert",
            "Imagen copiada al portapapeles",
        ],
    ),
    (
        "Cannot copy frame: {}",
        [
            "Cannot copy frame: {}",
            "کپی تصویر ممکن نشد: {}",
            "Bild konnte nicht kopiert werden: {}",
            "No se pudo copiar la imagen: {}",
        ],
    ),
    (
        "Burst capture started",
        [
            "Burst capture started",
            "عکس‌برداری پیاپی آغاز شد",
            "Serienaufnahme gestartet",
            "Ráfaga iniciada",
        ],
    ),
    (
        "Burst capture finished",
        [
            "Burst capture finished",
            "عکس‌برداری پیاپی تمام شد",
            "Serienaufnahme beendet",
            "Ráfaga terminada",
        ],
    ),
    (
        "Keyboard media keys: on",
        [
            "Keyboard media keys: on",
            "کلیدهای رسانهٔ کیبورد: روشن",
            "Medientasten der Tastatur: an",
            "Teclas multimedia del teclado: activadas",
        ],
    ),
    (
        "Keyboard media keys: off",
        [
            "Keyboard media keys: off",
            "کلیدهای رسانهٔ کیبورد: خاموش",
            "Medientasten der Tastatur: aus",
            "Teclas multimedia del teclado: desactivadas",
        ],
    ),
    (
        "At end of file",
        [
            "At end of file",
            "پایان فایل",
            "Dateiende",
            "Fin del archivo",
        ],
    ),
    (
        "Play the list in random order",
        [
            "Play the list in random order",
            "پخش تصادفی فهرست",
            "Liste zufällig abspielen",
            "Reproducir al azar",
        ],
    ),
    (
        "Wrap around instead of stopping",
        [
            "Wrap around instead of stopping",
            "بازگشت به آغاز به‌جای توقف",
            "Am Ende neu beginnen",
            "Volver al inicio",
        ],
    ),
    (
        "Compress loud peaks so quiet dialogue stays audible",
        [
            "Compress loud peaks so quiet dialogue stays audible",
            "فشرده‌سازی اوج‌های بلند تا گفت‌وگوی آرام شنیده شود",
            "Laute Spitzen dämpfen, leise Dialoge bleiben hörbar",
            "Comprimir picos para oír diálogos suaves",
        ],
    ),
    ("Higher", ["Higher", "بلندتر", "Höher", "Más alto"]),
    ("Lower", ["Lower", "آرام‌تر", "Tiefer", "Más bajo"]),
    ("Larger", ["Larger", "بزرگ‌تر", "Größer", "Mayor"]),
    ("Smaller", ["Smaller", "کوچک‌تر", "Kleiner", "Menor"]),
    (
        "Rotate 90°",
        ["Rotate 90°", "چرخش ۹۰°", "90° drehen", "Girar 90°"],
    ),
    (
        "Rotate 180°",
        ["Rotate 180°", "چرخش ۱۸۰°", "180° drehen", "Girar 180°"],
    ),
    (
        "Rotate 270°",
        ["Rotate 270°", "چرخش ۲۷۰°", "270° drehen", "Girar 270°"],
    ),
    (
        "Fullscreen   F11",
        [
            "Fullscreen   F11",
            "تمام صفحه   F11",
            "Vollbild   F11",
            "Pantalla completa   F11",
        ],
    ),
    (
        "Mini player  (Ctrl+Shift+M)",
        [
            "Mini player  (Ctrl+Shift+M)",
            "پخش‌کننده‌ی کوچک  (Ctrl+Shift+M)",
            "Mini-Player  (Strg+Umschalt+M)",
            "Mini reproductor  (Ctrl+Mayús+M)",
        ],
    ),
    (
        "Back to the full player (Ctrl+Shift+M)",
        [
            "Back to the full player (Ctrl+Shift+M)",
            "بازگشت به پخش‌کننده‌ی کامل (Ctrl+Shift+M)",
            "Zurück zum großen Player (Strg+Umschalt+M)",
            "Volver al reproductor (Ctrl+Mayús+M)",
        ],
    ),
    ("About", ["About", "درباره", "Über", "Acerca de"]),
    (
        "Keyboard shortcuts   F1",
        [
            "Keyboard shortcuts   F1",
            "میان‌برهای صفحه‌کلید   F1",
            "Tastenkürzel   F1",
            "Atajos de teclado   F1",
        ],
    ),
    (
        "Watch history…",
        [
            "Watch history…",
            "تاریخچه‌ی تماشا…",
            "Verlauf…",
            "Historial…",
        ],
    ),
    ("Neon", ["Neon", "نئون", "Neon", "Neón"]),
    (
        "Sweep the accent hue through the spectrum like RGB RAM",
        [
            "Sweep the accent hue through the spectrum like RGB RAM",
            "چرخش پیوسته‌ی رنگ در طیف مثل رم RGB",
            "Farbton wie RGB-RAM durchs Spektrum drehen",
            "Recorrer el espectro como RAM RGB",
        ],
    ),
    (
        "Audio output waveform",
        [
            "Audio output waveform",
            "موج خروجی صدا",
            "Audio-Wellenform",
            "Onda de salida",
        ],
    ),
    (
        "Play (Space)",
        [
            "Play (Space)",
            "پخش (Space)",
            "Abspielen (Leertaste)",
            "Reproducir (Espacio)",
        ],
    ),
    (
        "Pause (Space)",
        [
            "Pause (Space)",
            "مکث (Space)",
            "Pause (Leertaste)",
            "Pausa (Espacio)",
        ],
    ),
    (
        "Back 5s",
        ["Back 5s", "۵ ثانیه عقب", "5 s zurück", "5 s atrás"],
    ),
    (
        "Forward 5s",
        ["Forward 5s", "۵ ثانیه جلو", "5 s vor", "5 s adelante"],
    ),
    (
        "Back 10s (←)",
        [
            "Back 10s (←)",
            "۱۰ ثانیه عقب (←)",
            "10 s zurück (←)",
            "10 s atrás (←)",
        ],
    ),
    (
        "Forward 10s (→)",
        [
            "Forward 10s (→)",
            "۱۰ ثانیه جلو (→)",
            "10 s vor (→)",
            "10 s adelante (→)",
        ],
    ),
    (
        "Mute (M)",
        ["Mute (M)", "بی‌صدا (M)", "Stumm (M)", "Silencio (M)"],
    ),
    (
        "Loop (L)",
        ["Loop (L)", "تکرار (L)", "Wiederholen (L)", "Repetir (L)"],
    ),
    (
        "Looping (L)",
        [
            "Looping (L)",
            "در حال تکرار (L)",
            "Wiederholt (L)",
            "Repitiendo (L)",
        ],
    ),
    (
        "This file has no audio track",
        [
            "This file has no audio track",
            "این فایل مسیر صدا ندارد",
            "Diese Datei hat keine Tonspur",
            "Este archivo no tiene audio",
        ],
    ),
    ("Language", ["Language", "زبان", "Sprache", "Idioma"]),
    (
        "Interface language",
        [
            "Interface language",
            "زبان رابط",
            "Sprache der Oberfläche",
            "Idioma de la interfaz",
        ],
    ),
    (
        "Always on top",
        [
            "Always on top",
            "همیشه بالا",
            "Immer oben",
            "Siempre visible",
        ],
    ),
    (
        "Hardware decoding (D3D11)",
        [
            "Hardware decoding (D3D11)",
            "رمزگشایی سخت‌افزاری (D3D11)",
            "Hardware-Dekodierung (D3D11)",
            "Decodificación por hardware (D3D11)",
        ],
    ),
    (
        "Deinterlace",
        [
            "Deinterlace",
            "حذف درهم‌بافتگی",
            "Deinterlace",
            "Desentrelazar",
        ],
    ),
    (
        "Audio normalization",
        [
            "Audio normalization",
            "یکسان‌سازی صدا",
            "Audio-Normalisierung",
            "Normalización de audio",
        ],
    ),
    (
        "Night mode",
        ["Night mode", "حالت شب", "Nachtmodus", "Modo nocturno"],
    ),
    (
        "Playback statistics   S",
        [
            "Playback statistics   S",
            "آمار پخش   S",
            "Wiedergabestatistik   S",
            "Estadísticas   S",
        ],
    ),
    (
        "Media information",
        [
            "Media information",
            "اطلاعات رسانه",
            "Medieninfo",
            "Información del medio",
        ],
    ),
    (
        "Playlist panel   Ctrl+L",
        [
            "Playlist panel   Ctrl+L",
            "پنل فهرست پخش   Ctrl+L",
            "Wiedergabeliste   Strg+L",
            "Panel de lista   Ctrl+L",
        ],
    ),
    (
        "Accent color, RGB lighting and the shape of every button",
        [
            "Accent color, RGB lighting and the shape of every button",
            "رنگ تأکید، نورپردازی RGB و شکل همه‌ی دکمه‌ها",
            "Akzentfarbe, RGB-Beleuchtung und die Form aller Buttons",
            "Color de acento, RGB y forma de los botones",
        ],
    ),
    (
        "Go to time…",
        [
            "Go to time…",
            "رفتن به زمان…",
            "Zu Zeit springen…",
            "Ir a tiempo…",
        ],
    ),
    ("Off", ["Off", "خاموش", "Aus", "Apagado"]),
    (
        "Shuffle playlist",
        [
            "Shuffle playlist",
            "پخش تصادفی",
            "Liste mischen",
            "Mezclar lista",
        ],
    ),
    (
        "Repeat playlist",
        [
            "Repeat playlist",
            "تکرار فهرست",
            "Liste wiederholen",
            "Repetir lista",
        ],
    ),
    (
        "Clear second subtitles",
        [
            "Clear second subtitles",
            "حذف زیرنویس دوم",
            "Zweite Untertitel löschen",
            "Quitar segundos subtítulos",
        ],
    ),
    (
        "Bookmarks",
        ["Bookmarks", "نشانک‌ها", "Lesezeichen", "Marcadores"],
    ),
    (
        "Playback statistics",
        [
            "Playback statistics",
            "آمار پخش",
            "Wiedergabestatistik",
            "Estadísticas",
        ],
    ),
    (
        "Keyboard shortcuts",
        [
            "Keyboard shortcuts",
            "میان‌برهای صفحه‌کلید",
            "Tastenkürzel",
            "Atajos de teclado",
        ],
    ),
    (
        "Show subtitles   V",
        [
            "Show subtitles   V",
            "نمایش زیرنویس   V",
            "Untertitel zeigen   V",
            "Mostrar subtítulos   V",
        ],
    ),
    (
        "RGB lighting (animated)",
        [
            "RGB lighting (animated)",
            "نورپردازی RGB (متحرک)",
            "RGB-Beleuchtung (animiert)",
            "Iluminación RGB (animada)",
        ],
    ),
    (
        "Export A-B range as GIF…",
        [
            "Export A-B range as GIF…",
            "خروجی بازه‌ی A-B به‌صورت GIF…",
            "A-B-Bereich als GIF…",
            "Exportar rango A-B como GIF…",
        ],
    ),
    (
        "Export A-B range as MP4…",
        [
            "Export A-B range as MP4…",
            "خروجی بازه‌ی A-B به‌صورت MP4…",
            "A-B-Bereich als MP4…",
            "Exportar rango A-B como MP4…",
        ],
    ),
    ("minutes", ["minutes", "دقیقه", "Minuten", "minutos"]),
    ("Shuffle", ["Shuffle", "تصادفی", "Mischen", "Aleatorio"]),
    (
        "Repeat all",
        [
            "Repeat all",
            "تکرار همه",
            "Alles wiederholen",
            "Repetir todo",
        ],
    ),
    (
        "Show playlist panel   Ctrl+L",
        [
            "Show playlist panel   Ctrl+L",
            "نمایش پنل فهرست پخش   Ctrl+L",
            "Liste anzeigen   Strg+L",
            "Mostrar lista   Ctrl+L",
        ],
    ),
    (
        "Deinterlace on",
        [
            "Deinterlace on",
            "حذف درهم‌بافتگی روشن",
            "Deinterlace an",
            "Desentrelazado activo",
        ],
    ),
    (
        "Deinterlace off",
        [
            "Deinterlace off",
            "حذف درهم‌بافتگی خاموش",
            "Deinterlace aus",
            "Desentrelazado inactivo",
        ],
    ),
    (
        "Audio normalization on",
        [
            "Audio normalization on",
            "یکسان‌سازی صدا روشن",
            "Audio-Normalisierung an",
            "Normalización activa",
        ],
    ),
    (
        "Audio normalization off",
        [
            "Audio normalization off",
            "یکسان‌سازی صدا خاموش",
            "Audio-Normalisierung aus",
            "Normalización inactiva",
        ],
    ),
    (
        "Flip horizontal",
        [
            "Flip horizontal",
            "آینه‌ی افقی",
            "Horizontal spiegeln",
            "Voltear horizontal",
        ],
    ),
    (
        "Flip vertical",
        [
            "Flip vertical",
            "آینه‌ی عمودی",
            "Vertikal spiegeln",
            "Voltear vertical",
        ],
    ),
    (
        "Flip horizontal on",
        [
            "Flip horizontal on",
            "آینه‌ی افقی روشن",
            "Horizontal spiegeln an",
            "Volteo horizontal activo",
        ],
    ),
    (
        "Flip horizontal off",
        [
            "Flip horizontal off",
            "آینه‌ی افقی خاموش",
            "Horizontal spiegeln aus",
            "Volteo horizontal inactivo",
        ],
    ),
    (
        "Flip vertical on",
        [
            "Flip vertical on",
            "آینه‌ی عمودی روشن",
            "Vertikal spiegeln an",
            "Volteo vertical activo",
        ],
    ),
    (
        "Flip vertical off",
        [
            "Flip vertical off",
            "آینه‌ی عمودی خاموش",
            "Vertikal spiegeln aus",
            "Volteo vertical inactivo",
        ],
    ),
    (
        "Brightness",
        ["Brightness", "روشنایی", "Helligkeit", "Brillo"],
    ),
    ("Contrast", ["Contrast", "کنتراست", "Kontrast", "Contraste"]),
    (
        "Saturation",
        ["Saturation", "اشباع رنگ", "Sättigung", "Saturación"],
    ),
    ("Gamma", ["Gamma", "گاما", "Gamma", "Gamma"]),
    ("Zoom", ["Zoom", "بزرگ‌نمایی", "Zoom", "Zoom"]),
    (
        "Picture adjustments updated",
        [
            "Picture adjustments updated",
            "تنظیمات تصویر به‌روز شد",
            "Bildanpassungen aktualisiert",
            "Ajustes actualizados",
        ],
    ),
    (
        "Picture adjustments reset",
        [
            "Picture adjustments reset",
            "تنظیمات تصویر بازنشانی شد",
            "Bildanpassungen zurückgesetzt",
            "Ajustes restablecidos",
        ],
    ),
    (
        "Picture orientation reset",
        [
            "Picture orientation reset",
            "جهت تصویر بازنشانی شد",
            "Ausrichtung zurückgesetzt",
            "Orientación restablecida",
        ],
    ),
    (
        "Play / pause",
        [
            "Play / pause",
            "پخش / مکث",
            "Abspielen / Pause",
            "Reproducir / pausa",
        ],
    ),
    (
        "Seek 5 s",
        [
            "Seek 5 s",
            "جابه‌جایی ۵ ثانیه",
            "5 s springen",
            "Avanzar 5 s",
        ],
    ),
    ("Volume", ["Volume", "صدا", "Lautstärke", "Volumen"]),
    ("Mute", ["Mute", "بی‌صدا", "Stumm", "Silencio"]),
    (
        "Fullscreen",
        ["Fullscreen", "تمام صفحه", "Vollbild", "Pantalla completa"],
    ),
    (
        "Start / end",
        [
            "Start / end",
            "آغاز / پایان",
            "Anfang / Ende",
            "Inicio / fin",
        ],
    ),
    (
        "Open file",
        [
            "Open file",
            "باز کردن فایل",
            "Datei öffnen",
            "Abrir archivo",
        ],
    ),
    (
        "Slower / faster",
        [
            "Slower / faster",
            "کندتر / تندتر",
            "Langsamer / schneller",
            "Más lento / rápido",
        ],
    ),
    (
        "Next / previous frame",
        [
            "Next / previous frame",
            "فریم بعد / قبل",
            "Nächstes / voriges Bild",
            "Fotograma siguiente / anterior",
        ],
    ),
    ("Loop", ["Loop", "تکرار", "Wiederholen", "Repetir"]),
    (
        "Set A-B loop start / end",
        [
            "Set A-B loop start / end",
            "تعیین آغاز / پایان A-B",
            "A-B-Start / -Ende setzen",
            "Fijar inicio / fin A-B",
        ],
    ),
    (
        "Save frame as image",
        [
            "Save frame as image",
            "ذخیره‌ی فریم به‌صورت تصویر",
            "Bild speichern",
            "Guardar fotograma",
        ],
    ),
    (
        "Subtitles on / off",
        [
            "Subtitles on / off",
            "زیرنویس روشن / خاموش",
            "Untertitel an / aus",
            "Subtítulos sí / no",
        ],
    ),
    (
        "Move subtitles up / down",
        [
            "Move subtitles up / down",
            "جابه‌جایی زیرنویس بالا / پایین",
            "Untertitel hoch / runter",
            "Subir / bajar subtítulos",
        ],
    ),
    (
        "Subtitle delay − / +",
        [
            "Subtitle delay − / +",
            "تأخیر زیرنویس − / +",
            "Untertitelverzögerung − / +",
            "Retardo − / +",
        ],
    ),
    (
        "Subtitle size − / +",
        [
            "Subtitle size − / +",
            "اندازه‌ی زیرنویس − / +",
            "Untertitelgröße − / +",
            "Tamaño − / +",
        ],
    ),
    (
        "Previous / next file",
        [
            "Previous / next file",
            "فایل قبلی / بعدی",
            "Vorherige / nächste Datei",
            "Archivo anterior / siguiente",
        ],
    ),
    (
        "Playlist panel",
        [
            "Playlist panel",
            "پنل فهرست پخش",
            "Wiedergabeliste",
            "Panel de lista",
        ],
    ),
    (
        "Previous / next chapter",
        [
            "Previous / next chapter",
            "فصل قبلی / بعدی",
            "Voriges / nächstes Kapitel",
            "Capítulo anterior / siguiente",
        ],
    ),
    (
        "Statistics",
        ["Statistics", "آمار", "Statistik", "Estadísticas"],
    ),
    ("Flat", ["Flat", "بدون تغییر", "Flach", "Plano"]),
    (
        "Bass boost",
        [
            "Bass boost",
            "تقویت باس",
            "Bass-Boost",
            "Refuerzo de graves",
        ],
    ),
    ("Vocal", ["Vocal", "وکال", "Gesang", "Voz"]),
    ("Treble", ["Treble", "تقویت زیر", "Höhen", "Agudos"]),
    (
        "Language: {}",
        ["Language: {}", "زبان: {}", "Sprache: {}", "Idioma: {}"],
    ),
    ("Fit", ["Fit", "تناسب", "Einpassen", "Ajustar"]),
    (
        "Unknown playlist format: {}",
        [
            "Unknown playlist format: {}",
            "فرمت لیست پخش ناشناخته: {}",
            "Unbekanntes Wiedergabelisten-Format: {}",
            "Formato de lista de reproducción desconocido: {}",
        ],
    ),
    ("Search subtitles online", ["Search subtitles online", "جست‌وجوی زیرنویس آنلاین", "Untertitel online suchen", "Buscar subtítulos en línea"]),
    ("Search for: {}", ["Search for: {}", "جست‌وجوی: {}", "Suchen nach: {}", "Buscar: {}"]),
    ("OpenSubtitles API key", ["OpenSubtitles API key", "کلید API اوپن‌سابتایتل", "OpenSubtitles-API-Schlüssel", "Clave API de OpenSubtitles"]),
    ("Free key at opensubtitles.com/api", ["Free key at opensubtitles.com/api", "کلید رایگان در opensubtitles.com/api", "Kostenloser Schlüssel auf opensubtitles.com/api", "Clave gratis en opensubtitles.com/api"]),
    ("Searching…", ["Searching…", "در حال جست‌وجو…", "Suche…", "Buscando…"]),
    ("Search", ["Search", "جست‌وجو", "Suchen", "Buscar"]),
    ("Needs an OpenSubtitles API key", ["Needs an OpenSubtitles API key", "به کلید API اوپن‌سابتایتل نیاز است", "Ein OpenSubtitles-API-Schlüssel wird benötigt", "Necesita una clave API de OpenSubtitles"]),
    ("Online search needs a local video file", ["Online search needs a local video file", "جست‌وجوی آنلاین به فایل ویدیوی محلی نیاز دارد", "Die Onlinesuche benötigt eine lokale Videodatei", "La búsqueda en línea necesita un archivo de video local"]),
    ("Searching subtitles…", ["Searching subtitles…", "در حال جست‌وجوی زیرنویس…", "Suche Untertitel…", "Buscando subtítulos…"]),
    (
        "No subtitles loaded",
        [
            "No subtitles loaded",
            "زیرنویسی بارگذاری نشده",
            "Keine Untertitel geladen",
            "Sin subtítulos cargados",
        ],
    ),
    (
        "Subtitles on",
        [
            "Subtitles on",
            "زیرنویس روشن",
            "Untertitel an",
            "Subtítulos activos",
        ],
    ),
    (
        "Subtitles off",
        [
            "Subtitles off",
            "زیرنویس خاموش",
            "Untertitel aus",
            "Subtítulos inactivos",
        ],
    ),
    (
        "Subtitle position: {}%",
        [
            "Subtitle position: {}%",
            "جایگاه زیرنویس: {}%",
            "Untertitelposition: {}%",
            "Posición de subtítulos: {}%",
        ],
    ),
    (
        "Subtitle delay: {} ms",
        [
            "Subtitle delay: {} ms",
            "تأخیر زیرنویس: {} میلی‌ثانیه",
            "Untertitelverzögerung: {} ms",
            "Retardo de subtítulos: {} ms",
        ],
    ),
    (
        "Subtitle size: {}%",
        [
            "Subtitle size: {}%",
            "اندازه‌ی زیرنویس: {}%",
            "Untertitelgröße: {}%",
            "Tamaño de subtítulos: {}%",
        ],
    ),
    (
        "Video: {}",
        ["Video: {}", "تصویر: {}", "Bild: {}", "Vídeo: {}"],
    ),
    (
        "Rotation {}°",
        ["Rotation {}°", "چرخش {}°", "Drehung {}°", "Rotación {}°"],
    ),
    (
        "Fit (keep aspect)",
        [
            "Fit (keep aspect)",
            "تناسب (حفظ نسبت)",
            "Einpassen",
            "Ajustar (proporción)",
        ],
    ),
    ("Stretch", ["Stretch", "کشیده", "Strecken", "Estirar"]),
    ("Fill", ["Fill", "پرکردن", "Füllen", "Rellenar"]),
    (
        "Sleep timer: {} min",
        [
            "Sleep timer: {} min",
            "تایمر خواب: {} دقیقه",
            "Sleep-Timer: {} Min.",
            "Temporizador: {} min",
        ],
    ),
    (
        "Sleep timer: pause at end of file",
        [
            "Sleep timer: pause at end of file",
            "تایمر خواب: توقف در پایان فایل",
            "Sleep-Timer: Pause am Dateiende",
            "Temporizador: pausa al final",
        ],
    ),
    (
        "Sleep timer off",
        [
            "Sleep timer off",
            "تایمر خواب خاموش",
            "Sleep-Timer aus",
            "Temporizador apagado",
        ],
    ),
    (
        "Night mode on",
        [
            "Night mode on",
            "حالت شب روشن",
            "Nachtmodus an",
            "Modo nocturno activo",
        ],
    ),
    (
        "Night mode off",
        [
            "Night mode off",
            "حالت شب خاموش",
            "Nachtmodus aus",
            "Modo nocturno inactivo",
        ],
    ),
    (
        "Playlist shuffle on",
        [
            "Playlist shuffle on",
            "پخش تصادفی روشن",
            "Liste mischen an",
            "Aleatorio activo",
        ],
    ),
    (
        "Playlist shuffle off",
        [
            "Playlist shuffle off",
            "پخش تصادفی خاموش",
            "Liste mischen aus",
            "Aleatorio inactivo",
        ],
    ),
    (
        "Repeat all on",
        [
            "Repeat all on",
            "تکرار همه روشن",
            "Alles wiederholen an",
            "Repetir todo activo",
        ],
    ),
    (
        "Repeat all off",
        [
            "Repeat all off",
            "تکرار همه خاموش",
            "Alles wiederholen aus",
            "Repetir todo inactivo",
        ],
    ),
    (
        "Chapter {}",
        ["Chapter {}", "فصل {}", "Kapitel {}", "Capítulo {}"],
    ),
    (
        "Last chapter",
        [
            "Last chapter",
            "آخرین فصل",
            "Letztes Kapitel",
            "Último capítulo",
        ],
    ),
    (
        "First chapter",
        [
            "First chapter",
            "نخستین فصل",
            "Erstes Kapitel",
            "Primer capítulo",
        ],
    ),
    (
        "Jump to {}",
        ["Jump to {}", "رفتن به {}", "Springe zu {}", "Ir a {}"],
    ),
    (
        "Type a time like 1:23 or 0:01:23",
        [
            "Type a time like 1:23 or 0:01:23",
            "زمانی مثل 1:23 یا 0:01:23 را بنویسید",
            "Zeit wie 1:23 oder 0:01:23 eingeben",
            "Escribe 1:23 o 0:01:23",
        ],
    ),
    (
        "Bookmark added at {}",
        [
            "Bookmark added at {}",
            "نشانک در {} افزوده شد",
            "Lesezeichen bei {}",
            "Marcador en {}",
        ],
    ),
    (
        "Bookmarks cleared for this file",
        [
            "Bookmarks cleared for this file",
            "نشانک‌های این فایل پاک شد",
            "Lesezeichen gelöscht",
            "Marcadores borrados",
        ],
    ),
    (
        "Playlist saved: {}",
        [
            "Playlist saved: {}",
            "فهرست پخش ذخیره شد: {}",
            "Liste gespeichert: {}",
            "Lista guardada: {}",
        ],
    ),
    (
        "Playlist: {} file(s)",
        [
            "Playlist: {} file(s)",
            "فهرست پخش: {} فایل",
            "Liste: {} Datei(en)",
            "Lista: {} archivo(s)",
        ],
    ),
    (
        "Audio output: {}",
        [
            "Audio output: {}",
            "خروجی صدا: {}",
            "Audioausgabe: {}",
            "Salida de audio: {}",
        ],
    ),
    (
        "Audio tone: {}",
        [
            "Audio tone: {}",
            "رنگ صدا: {}",
            "Klangfarbe: {}",
            "Tono de audio: {}",
        ],
    ),
    (
        "Always on top: on",
        [
            "Always on top: on",
            "همیشه بالا: روشن",
            "Immer oben: an",
            "Siempre visible: activo",
        ],
    ),
    (
        "Always on top: off",
        [
            "Always on top: off",
            "همیشه بالا: خاموش",
            "Immer oben: aus",
            "Siempre visible: inactivo",
        ],
    ),
    ("Seek {}", ["Seek {}", "پرش به {}", "Springe zu {}", "Ir a {}"]),
    (
        "Seek step",
        ["Seek step", "گام پرش", "Sprungweite", "Paso de salto"],
    ),
    (
        "Path",
        ["Path", "مسیر", "Pfad", "Ruta"],
    ),
    (
        "Resolution",
        ["Resolution", "رزولوشن", "Auflösung", "Resolución"],
    ),
    (
        "Duration",
        ["Duration", "مدت", "Dauer", "Duración"],
    ),
    (
        "FPS",
        ["FPS", "نرخ فریم", "FPS", "FPS"],
    ),
    (
        "Video codec",
        ["Video codec", "کدک ویدیو", "Videocodec", "Códec de vídeo"],
    ),
    (
        "Audio codec",
        ["Audio codec", "کدک صدا", "Audiocodec", "Códec de audio"],
    ),
    (
        "Audio tracks",
        ["Audio tracks", "ترک‌های صدا", "Audiospuren", "Pistas de audio"],
    ),
    (
        "Subtitle tracks",
        [
            "Subtitle tracks",
            "ترک‌های زیرنویس",
            "Untertitelspuren",
            "Pistas de subtítulos",
        ],
    ),
    (
        "Unlimited",
        ["Unlimited", "بی‌نهایت", "Unbegrenzt", "Sin límite"],
    ),
    (
        "Frame rate: unlimited",
        [
            "Frame rate: unlimited",
            "نرخ فریم: بی‌نهایت",
            "Bildrate: unbegrenzt",
            "Fotogramas: sin límite",
        ],
    ),
    (
        "Frame rate limit: {} fps",
        [
            "Frame rate limit: {} fps",
            "محدودیت نرخ فریم: {} fps",
            "Bildratenlimit: {} fps",
            "Límite de fotogramas: {} fps",
        ],
    ),
    (
        "Source: {} fps",
        [
            "Source: {} fps",
            "منبع: {} fps",
            "Quelle: {} fps",
            "Fuente: {} fps",
        ],
    ),
    (
        "Fullscreen (F11)",
        [
            "Fullscreen (F11)",
            "تمام‌صفحه (F11)",
            "Vollbild (F11)",
            "Pantalla completa (F11)",
        ],
    ),
    (
        "Fullscreen on",
        ["Fullscreen on", "تمام‌صفحه روشن", "Vollbild an", "Pantalla completa"],
    ),
    (
        "Fullscreen off",
        [
            "Fullscreen off",
            "تمام‌صفحه خاموش",
            "Vollbild aus",
            "Pantalla completa off",
        ],
    ),
    (
        "Loop on",
        ["Loop on", "تکرار روشن", "Wiederholung an", "Repetición activa"],
    ),
    (
        "Loop off",
        ["Loop off", "تکرار خاموش", "Wiederholung aus", "Repetición inactiva"],
    ),
    (
        "Mini player off",
        ["Mini player off", "پخش‌کننده‌ی کوچک خاموش", "Mini-Player aus", "Mini reproductor off"],
    ),
    (
        "Mini player: click Restore to return",
        [
            "Mini player: click Restore to return",
            "پخش‌کننده‌ی کوچک: برای بازگشت، روی «بازگرداندن» کلیک کنید",
            "Mini-Player: zum Zurückkehren auf Wiederherstellen klicken",
            "Mini reproductor: pulsa Restaurar para volver",
        ],
    ),
    (
        "Play / pause (Space)",
        [
            "Play / pause (Space)",
            "پخش / توقف (Space)",
            "Wiedergabe / Pause (Leertaste)",
            "Reproducir / pausar (Espacio)",
        ],
    ),
    (
        "Mute   M",
        ["Mute   M", "بی‌صدا   M", "Stumm   M", "Silencio   M"],
    ),
    (
        "Speed {}x",
        [
            "Speed {}x",
            "سرعت {}×",
            "Geschwindigkeit {}x",
            "Velocidad {}x",
        ],
    ),
    (
        "Step {} frame(s)",
        [
            "Step {} frame(s)",
            "{} فریم جابه‌جا شد",
            "{} Bild(er) weiter",
            "{} fotograma(s)",
        ],
    ),
    (
        "A {}  B {}",
        ["A {}  B {}", "A {}  B {}", "A {}  B {}", "A {}  B {}"],
    ),
    (
        "A-B loop cleared",
        [
            "A-B loop cleared",
            "حلقه‌ی A-B پاک شد",
            "A-B-Schleife gelöscht",
            "Bucle A-B borrado",
        ],
    ),
    (
        "A-B: point A set ({})",
        [
            "A-B: point A set ({})",
            "A-B: نقطه‌ی A ثبت شد ({})",
            "A-B: Punkt A gesetzt ({})",
            "A-B: punto A fijado ({})",
        ],
    ),
    (
        "A-B: point B set ({})",
        [
            "A-B: point B set ({})",
            "A-B: نقطه‌ی B ثبت شد ({})",
            "A-B: Punkt B gesetzt ({})",
            "A-B: punto B fijado ({})",
        ],
    ),
    (
        "Playlist cleared",
        [
            "Playlist cleared",
            "فهرست پخش پاک شد",
            "Wiedergabeliste geleert",
            "Lista vaciada",
        ],
    ),
    (
        "No files in the playlist.",
        [
            "No files in the playlist.",
            "هیچ فایلی در فهرست پخش نیست.",
            "Keine Dateien in der Wiedergabeliste.",
            "No hay archivos en la lista.",
        ],
    ),
    (
        "{} file(s) remembered",
        [
            "{} file(s) remembered",
            "{} فایل به یاد سپرده شده",
            "{} Datei(en) gemerkt",
            "{} archivo(s) recordados",
        ],
    ),
    (
        "Start of playlist",
        [
            "Start of playlist",
            "ابتدا فهرست پخش",
            "Anfang der Wiedergabeliste",
            "Inicio de la lista",
        ],
    ),
    (
        "End of playlist",
        [
            "End of playlist",
            "پایان فهرست پخش",
            "Ende der Wiedergabeliste",
            "Fin de la lista",
        ],
    ),
    (
        "Offset: {}%  (Ctrl+↑ / Ctrl+↓)",
        [
            "Offset: {}%  (Ctrl+↑ / Ctrl+↓)",
            "جابه‌جایی: {}%  (Ctrl+↑ / Ctrl+↓)",
            "Versatz: {}%  (Ctrl+↑ / Ctrl+↓)",
            "Desplazamiento: {}%  (Ctrl+↑ / Ctrl+↓)",
        ],
    ),
    (
        "Delay: {} ms  (G / H)",
        [
            "Delay: {} ms  (G / H)",
            "تأخیر: {} ms  (G / H)",
            "Verzögerung: {} ms  (G / H)",
            "Retardo: {} ms  (G / H)",
        ],
    ),
    (
        "Scale: {}%  (Z / X)",
        [
            "Scale: {}%  (Z / X)",
            "مقیاس: {}%  (Z / X)",
            "Skalierung: {}%  (Z / X)",
            "Escala: {}%  (Z / X)",
        ],
    ),
    (
        "Background opacity",
        [
            "Background opacity",
            "شفافیت پس‌زمینه",
            "Deckkraft des Hintergrunds",
            "Opacidad del fondo",
        ],
    ),
    (
        "Text outline",
        ["Text outline", "خط دور متن", "Textkontur", "Contorno del texto"],
    ),
    (
        "Sleep at end",
        ["Sleep at end", "خواب در پایان", "Schlaf am Ende", "Suspender al final"],
    ),
    (
        "Sleep {}:{}",
        [
            "Sleep {}:{}",
            "خواب {}:{}",
            "Schlaf {}:{}",
            "Suspender {}:{}",
        ],
    ),
    (
        "Audio delay: {} ms",
        [
            "Audio delay: {} ms",
            "تأخیر صدا: {} ms",
            "Audioverzögerung: {} ms",
            "Retardo de audio: {} ms",
        ],
    ),
    (
        "Cannot change audio output: {}",
        [
            "Cannot change audio output: {}",
            "تغییر خروجی صدا ممکن نشد: {}",
            "Audioausgabe konnte nicht geändert werden: {}",
            "No se pudo cambiar la salida de audio: {}",
        ],
    ),
    (
        "Subtitles: {}",
        [
            "Subtitles: {}",
            "زیرنویس: {}",
            "Untertitel: {}",
            "Subtítulos: {}",
        ],
    ),
    (
        "Second subtitles: {}",
        [
            "Second subtitles: {}",
            "زیرنویس دوم: {}",
            "Zweite Untertitel: {}",
            "Segundo subtítulo: {}",
        ],
    ),
    (
        "Cannot load subtitles: {}",
        [
            "Cannot load subtitles: {}",
            "بارگذاری زیرنویس ممکن نشد: {}",
            "Untertitel konnten nicht geladen werden: {}",
            "No se pudo cargar el subtítulo: {}",
        ],
    ),
    (
        "Cannot load second subtitles: {}",
        [
            "Cannot load second subtitles: {}",
            "بارگذاری زیرنویس دوم ممکن نشد: {}",
            "Zweite Untertitel konnten nicht geladen werden: {}",
            "No se pudo cargar el segundo subtítulo: {}",
        ],
    ),
    (
        "Subtitles: track {}",
        [
            "Subtitles: track {}",
            "زیرنویس: ترک {}",
            "Untertitel: Spur {}",
            "Subtítulos: pista {}",
        ],
    ),
    (
        "no subtitles",
        ["no subtitles", "بدون زیرنویس", "keine Untertitel", "sin subtítulos"],
    ),
    (
        "{} ({} lines)",
        [
            "{} ({} lines)",
            "{} ({} خط)",
            "{} ({} Zeilen)",
            "{} ({} líneas)",
        ],
    ),
    (
        "internal track {} ({} cues)",
        [
            "internal track {} ({} cues)",
            "ترک داخلی {} ({} زیرنویس)",
            "interne Spur {} ({} Einträge)",
            "pista interna {} ({} entradas)",
        ],
    ),
    (
        "  (bitmap, unsupported)",
        [
            "  (bitmap, unsupported)",
            "  (بیت‌مپ، پشتیبانی نمی‌شود)",
            "  (Bitmap, nicht unterstützt)",
            "  (mapa de bits, no compatible)",
        ],
    ),
    (
        "Opened: {}",
        ["Opened: {}", "باز شد: {}", "Geöffnet: {}", "Abierto: {}"],
    ),
    (
        "Cannot open file: {}",
        [
            "Cannot open file: {}",
            "باز کردن فایل ممکن نشد: {}",
            "Datei konnte nicht geöffnet werden: {}",
            "No se pudo abrir el archivo: {}",
        ],
    ),
    (
        "{} (resumed)",
        [
            "{} (resumed)",
            "{} (از همان‌جا ادامه)",
            "{} (fortgesetzt)",
            "{} (reanudado)",
        ],
    ),
    (
        "Screenshots: {}",
        [
            "Screenshots: {}",
            "تصاویر: {}",
            "Screenshots: {}",
            "Capturas: {}",
        ],
    ),
    (
        "Screenshots: next to the video",
        [
            "Screenshots: next to the video",
            "تصاویر: کنار ویدیو",
            "Screenshots: neben dem Video",
            "Capturas: junto al vídeo",
        ],
    ),
    (
        "No picture to save yet",
        [
            "No picture to save yet",
            "هنوز تصویری برای ذخیره نیست",
            "Noch kein Bild zum Speichern",
            "Todavía no hay imagen para guardar",
        ],
    ),
    (
        "Saved {}",
        ["Saved {}", "ذخیره شد: {}", "Gespeichert: {}", "Guardado: {}"],
    ),
    (
        "Saved {} ({} frames, {}x{})",
        [
            "Saved {} ({} frames, {}x{})",
            "ذخیره شد {} ({} فریم، {}×{})",
            "Gespeichert {} ({} Bilder, {}x{})",
            "Guardado {} ({} fotogramas, {}x{})",
        ],
    ),
    (
        "Cannot save frame: {}",
        [
            "Cannot save frame: {}",
            "ذخیره‌ی تصویر ممکن نشد: {}",
            "Bild konnte nicht gespeichert werden: {}",
            "No se pudo guardar la imagen: {}",
        ],
    ),
    (
        "Clip export failed: {}",
        [
            "Clip export failed: {}",
            "خروجی کلیپ ناموفق بود: {}",
            "Clip-Export fehlgeschlagen: {}",
            "Error al exportar el clip: {}",
        ],
    ),
    (
        "Clips need a local file",
        [
            "Clips need a local file",
            "کلیپ به یک فایل محلی نیاز دارد",
            "Clips brauchen eine lokale Datei",
            "Los clips necesitan un archivo local",
        ],
    ),
    (
        "Exporting GIF {} …",
        [
            "Exporting GIF {} …",
            "در حال ساخت GIF {} …",
            "GIF wird exportiert {} …",
            "Exportando GIF {} …",
        ],
    ),
    (
        "Exporting MP4 {} …",
        [
            "Exporting MP4 {} …",
            "در حال ساخت MP4 {} …",
            "MP4 wird exportiert {} …",
            "Exportando MP4 {} …",
        ],
    ),
    (
        "Open a video first",
        [
            "Open a video first",
            "اول یک ویدیو باز کنید",
            "Zuerst ein Video öffnen",
            "Abre primero un vídeo",
        ],
    ),
    (
        "Mark A and B first (A and B keys)",
        [
            "Mark A and B first (A and B keys)",
            "اول A و B را علامت بزنید (کلیدهای A و B)",
            "Zuerst A und B setzen (Tasten A und B)",
            "Marca A y B primero (teclas A y B)",
        ],
    ),
    (
        " at frame {} pts {}s",
        [
            " at frame {} pts {}s",
            " در فریم {}، زمان {}s",
            " bei Frame {}, Zeit {}s",
            " en el fotograma {}, tiempo {}s",
        ],
    ),
    (
        " at pts {}s",
        [
            " at pts {}s",
            " در زمان {}s",
            " bei Zeit {}s",
            " en el tiempo {}s",
        ],
    ),
    (
        " /s",
        [" /s", " /ث", " /s", " /s"],
    ),
    (
        "Applies to the next file. Falls back to software when the GPU or codec is unsupported.",
        [
            "Applies to the next file. Falls back to software when the GPU or codec is unsupported.",
            "روی فایل بعدی اعمال می‌شود. اگر GPU یا کدک پشتیبانی نشود، به پخش نرم‌افزاری برمی‌گردد.",
            "Gilt für die nächste Datei. Fällt auf Software zurück, wenn GPU oder Codec nicht unterstützt werden.",
            "Se aplica al siguiente archivo. Vuelve al modo software si la GPU o el códec no son compatibles.",
        ],
    ),
    (
        "A Rust video player: winit + wgpu + egui + ffmpeg-next + cpal",
        [
            "A Rust video player: winit + wgpu + egui + ffmpeg-next + cpal",
            "یک پخش‌کننده‌ی ویدیو با Rust: winit + wgpu + egui + ffmpeg-next + cpal",
            "Ein Videoplayer in Rust: winit + wgpu + egui + ffmpeg-next + cpal",
            "Un reproductor de vídeo en Rust: winit + wgpu + egui + ffmpeg-next + cpal",
        ],
    ),
    (
        "Hardware-accelerated UI, FFmpeg decoding, audio clock driven A/V sync.",
        [
            "Hardware-accelerated UI, FFmpeg decoding, audio clock driven A/V sync.",
            "رابط شتاب‌یافته با سخت‌افزار، رمزگشایی با FFmpeg، هم‌زمانی تصویر و صدا بر پایه‌ی ساعت صدا.",
            "Hardwarebeschleunigte Oberfläche, FFmpeg-Dekodierung, A/V-Sync über die Audiouhr.",
            "Interfaz acelerada por hardware, decodificación FFmpeg y sincronía A/V guiada por el reloj de audio.",
        ],
    ),
    (
        "Download subtitles from URL...",
        [
            "Download subtitles from URL...",
            "دانلود زیرنویس از نشانی...",
            "Untertitel von URL herunterladen...",
            "Descargar subtítulos desde URL...",
        ],
    ),
    (
        "Download subtitles",
        [
            "Download subtitles",
            "دانلود زیرنویس",
            "Untertitel herunterladen",
            "Descargar subtítulos",
        ],
    ),
    (
        "Subtitle URL (http or https):",
        [
            "Subtitle URL (http or https):",
            "نشانی زیرنویس (http یا https):",
            "Untertitel-URL (http oder https):",
            "URL del subtítulo (http o https):",
        ],
    ),
    (
        "Download",
        ["Download", "دانلود", "Herunterladen", "Descargar"],
    ),
    (
        "Downloading subtitles…",
        [
            "Downloading subtitles…",
            "در حال دانلود زیرنویس…",
            "Untertitel werden heruntergeladen…",
            "Descargando subtítulos…",
        ],
    ),
    (
        "Cannot download subtitles: {}",
        [
            "Cannot download subtitles: {}",
            "دانلود زیرنویس ممکن نشد: {}",
            "Untertitel konnten nicht heruntergeladen werden: {}",
            "No se pudieron descargar los subtítulos: {}",
        ],
    ),
    (
        "Check for updates...",
        [
            "Check for updates...",
            "بررسی به‌روزرسانی...",
            "Nach Updates suchen...",
            "Buscar actualizaciones...",
        ],
    ),
    (
        "Check for updates",
        [
            "Check for updates",
            "بررسی به‌روزرسانی",
            "Nach Updates suchen",
            "Buscar actualizaciones",
        ],
    ),
    (
        "Checking for updates…",
        [
            "Checking for updates…",
            "در حال بررسی به‌روزرسانی…",
            "Suche nach Updates…",
            "Buscando actualizaciones…",
        ],
    ),
    (
        "Check again",
        ["Check again", "بررسی دوباره", "Erneut prüfen", "Comprobar de nuevo"],
    ),
    (
        "A newer release is available: {}",
        [
            "A newer release is available: {}",
            "نسخه‌ی تازه‌تری موجود است: {}",
            "Eine neuere Version ist verfügbar: {}",
            "Hay una versión más reciente: {}",
        ],
    ),
    (
        "You are up to date ({}).",
        [
            "You are up to date ({}).",
            "شما به‌روز هستید ({}).",
            "Sie sind auf dem neuesten Stand ({}).",
            "Está actualizado ({}).",
        ],
    ),
    (
        "Cannot read the release information",
        [
            "Cannot read the release information",
            "اطلاعات نسخه خوانده نشد",
            "Die Versionsinformationen konnten nicht gelesen werden",
            "No se pudo leer la información de la versión",
        ],
    ),
    (
        "Update check failed: {}",
        [
            "Update check failed: {}",
            "بررسی به‌روزرسانی ناموفق بود: {}",
            "Updateprüfung fehlgeschlagen: {}",
            "Error al buscar actualizaciones: {}",
        ],
    ),
    (
        "Media library...",
        [
            "Media library...",
            "کتابخانه‌ی رسانه...",
            "Medienbibliothek...",
            "Biblioteca multimedia...",
        ],
    ),
    (
        "Media library",
        [
            "Media library",
            "کتابخانه‌ی رسانه",
            "Medienbibliothek",
            "Biblioteca multimedia",
        ],
    ),
    (
        "No video files in this folder",
        [
            "No video files in this folder",
            "فایل ویدیویی در این پوشه نیست",
            "Keine Videodateien in diesem Ordner",
            "No hay archivos de vídeo en esta carpeta",
        ],
    ),
    (
        "Folder: {}",
        ["Folder: {}", "پوشه: {}", "Ordner: {}", "Carpeta: {}"],
    ),
    (
        "Add library folder...",
        [
            "Add library folder...",
            "افزودن پوشه به کتابخانه…",
            "Bibliotheksordner hinzufügen...",
            "Añadir carpeta a la biblioteca...",
        ],
    ),
    (
        "Refresh library",
        [
            "Refresh library",
            "به‌روزرسانی کتابخانه",
            "Bibliothek aktualisieren",
            "Actualizar biblioteca",
        ],
    ),
    (
        "Cancel scan",
        [
            "Cancel scan",
            "لغو پویش",
            "Suche abbrechen",
            "Cancelar exploración",
        ],
    ),
    (
        "Library folders",
        [
            "Library folders",
            "پوشه‌های کتابخانه",
            "Bibliotheksordner",
            "Carpetas de la biblioteca",
        ],
    ),
    (
        "Remove folder from library",
        [
            "Remove folder from library",
            "حذف پوشه از کتابخانه",
            "Ordner aus Bibliothek entfernen",
            "Quitar carpeta de la biblioteca",
        ],
    ),
    (
        "Folder unavailable",
        [
            "Folder unavailable",
            "پوشه در دسترس نیست",
            "Ordner nicht verfügbar",
            "Carpeta no disponible",
        ],
    ),
    (
        "Search library...",
        [
            "Search library...",
            "جست‌وجو در کتابخانه…",
            "Bibliothek durchsuchen...",
            "Buscar en la biblioteca...",
        ],
    ),
    (
        "Scanning folders...",
        [
            "Scanning folders...",
            "در حال پویش پوشه‌ها…",
            "Ordner werden durchsucht...",
            "Explorando carpetas...",
        ],
    ),
    (
        "Library limit reached (20,000 videos)",
        [
            "Library limit reached (20,000 videos)",
            "ظرفیت کتابخانه پر شد (۲۰٬۰۰۰ ویدیو)",
            "Bibliothekslimit erreicht (20.000 Videos)",
            "Límite de biblioteca alcanzado (20.000 vídeos)",
        ],
    ),
    (
        "Unavailable folders or files",
        [
            "Unavailable folders or files",
            "پوشه‌ها یا فایل‌های خارج از دسترس",
            "Nicht verfügbare Ordner oder Dateien",
            "Carpetas o archivos no disponibles",
        ],
    ),
    (
        "No matching videos",
        [
            "No matching videos",
            "ویدیوی منطبقی یافت نشد",
            "Keine passenden Videos",
            "No hay vídeos coincidentes",
        ],
    ),
    (
        "Watched",
        [
            "Watched",
            "دیده‌شده",
            "Angesehen",
            "Visto",
        ],
    ),
    (
        "Unwatched",
        [
            "Unwatched",
            "دیده‌نشده",
            "Nicht angesehen",
            "No visto",
        ],
    ),
    (
        "Unfinished",
        [
            "Unfinished",
            "ناتمام",
            "Nicht beendet",
            "Sin terminar",
        ],
    ),
    (
        "All videos",
        [
            "All videos",
            "همهٔ ویدیوها",
            "Alle Videos",
            "Todos los vídeos",
        ],
    ),
    (
        "Mark as watched",
        [
            "Mark as watched",
            "علامت‌گذاری به‌عنوان دیده‌شده",
            "Als angesehen markieren",
            "Marcar como visto",
        ],
    ),
    (
        "Mark as unwatched",
        [
            "Mark as unwatched",
            "علامت‌گذاری به‌عنوان دیده‌نشده",
            "Als nicht angesehen markieren",
            "Marcar como no visto",
        ],
    ),
    (
        "Continue at",
        [
            "Continue at",
            "ادامه از",
            "Fortsetzen bei",
            "Continuar en",
        ],
    ),
    (
        "Subtitle transcript",
        [
            "Subtitle transcript",
            "متن زیرنویس",
            "Untertiteltranskript",
            "Transcripción de subtítulos",
        ],
    ),
    (
        "For internal tracks, only decoded lines are available. Bitmap tracks have no searchable text.",
        [
            "For internal tracks, only decoded lines are available. Bitmap tracks have no searchable text.",
            "از ترک‌های داخلی، فقط خط‌های رمزگشایی‌شده در دسترس‌اند. ترک‌های تصویری متن قابل جست‌وجو ندارند.",
            "Bei internen Spuren sind nur dekodierte Zeilen verfügbar. Bitmap-Spuren haben keinen durchsuchbaren Text.",
            "En las pistas internas solo están disponibles las líneas decodificadas. Las pistas de imagen no tienen texto que se pueda buscar.",
        ],
    ),
    (
        "Copy matching text",
        [
            "Copy matching text",
            "کپی متن منطبق",
            "Passenden Text kopieren",
            "Copiar texto coincidente",
        ],
    ),
    (
        "Synchronize timing…",
        [
            "Synchronize timing…",
            "همگام‌سازی زمان‌بندی…",
            "Zeitpunkte synchronisieren…",
            "Sincronizar tiempos…",
        ],
    ),
    (
        "No matching subtitle lines",
        [
            "No matching subtitle lines",
            "خط زیرنویس منطبقی یافت نشد",
            "Keine passenden Untertitelzeilen",
            "No hay líneas de subtítulos coincidentes",
        ],
    ),
    (
        "Seek to this line",
        [
            "Seek to this line",
            "رفتن به این خط",
            "Zu dieser Zeile springen",
            "Ir a esta línea",
        ],
    ),
    (
        "Copy",
        [
            "Copy",
            "کپی",
            "Kopieren",
            "Copiar",
        ],
    ),
    (
        "Two-point subtitle synchronization",
        [
            "Two-point subtitle synchronization",
            "همگام‌سازی دونقطه‌ای زیرنویس",
            "Zweipunkt-Untertitelsynchronisierung",
            "Sincronización de subtítulos con dos puntos",
        ],
    ),
    (
        "Match two subtitle lines with the times they are spoken in the video. All times are in seconds.",
        [
            "Match two subtitle lines with the times they are spoken in the video. All times are in seconds.",
            "زمان دو خط زیرنویس را با زمان گفتن آن‌ها در ویدیو تطبیق دهید. همهٔ زمان‌ها بر حسب ثانیه‌اند.",
            "Ordnen Sie zwei Untertitelzeilen ihren Sprechzeiten im Video zu. Alle Zeiten sind in Sekunden.",
            "Ajusta dos líneas de subtítulos a los momentos en que se dicen en el vídeo. Todos los tiempos están en segundos.",
        ],
    ),
    (
        "Internal tracks export only the lines decoded so far. Load an external subtitle file to correct the entire track.",
        [
            "Internal tracks export only the lines decoded so far. Load an external subtitle file to correct the entire track.",
            "از ترک‌های داخلی فقط خط‌های رمزگشایی‌شده تا این لحظه ذخیره می‌شوند. برای اصلاح کل ترک، یک فایل زیرنویس خارجی بارگذاری کنید.",
            "Interne Spuren exportieren nur die bisher dekodierten Zeilen. Laden Sie eine externe Untertiteldatei, um die gesamte Spur zu korrigieren.",
            "Las pistas internas solo exportan las líneas decodificadas hasta ahora. Carga un archivo de subtítulos externo para corregir toda la pista.",
        ],
    ),
    (
        "Subtitle time",
        [
            "Subtitle time",
            "زمان زیرنویس",
            "Untertitelzeit",
            "Tiempo del subtítulo",
        ],
    ),
    (
        "Video time",
        [
            "Video time",
            "زمان ویدیو",
            "Videozeit",
            "Tiempo del vídeo",
        ],
    ),
    (
        "Reference 1",
        [
            "Reference 1",
            "مرجع ۱",
            "Referenz 1",
            "Referencia 1",
        ],
    ),
    (
        "Reference 2",
        [
            "Reference 2",
            "مرجع ۲",
            "Referenz 2",
            "Referencia 2",
        ],
    ),
    (
        "Choose a subtitle line…",
        [
            "Choose a subtitle line…",
            "انتخاب یک خط زیرنویس…",
            "Untertitelzeile wählen…",
            "Elegir una línea de subtítulos…",
        ],
    ),
    (
        "The line picker fills Reference 1. Enter Reference 2 from a later line, or copy its time from the transcript.",
        [
            "The line picker fills Reference 1. Enter Reference 2 from a later line, or copy its time from the transcript.",
            "انتخاب خط، مرجع ۱ را پر می‌کند. مرجع ۲ را از خطی بعدتر وارد کنید یا زمان آن را از متن زیرنویس کپی کنید.",
            "Die Zeilenauswahl füllt Referenz 1. Geben Sie Referenz 2 aus einer späteren Zeile ein oder kopieren Sie deren Zeit aus dem Transkript.",
            "El selector rellena la Referencia 1. Introduce la Referencia 2 de una línea posterior o copia su tiempo de la transcripción.",
        ],
    ),
    (
        "Timing scale:",
        [
            "Timing scale:",
            "ضریب زمان:",
            "Zeitfaktor:",
            "Escala de tiempo:",
        ],
    ),
    (
        "Offset:",
        [
            "Offset:",
            "جابه‌جایی:",
            "Versatz:",
            "Desplazamiento:",
        ],
    ),
    (
        "Save adjusted SRT and load…",
        [
            "Save adjusted SRT and load…",
            "ذخیره و بارگذاری SRT اصلاح‌شده…",
            "Angepasste SRT speichern und laden…",
            "Guardar y cargar SRT ajustado…",
        ],
    ),
    (
        "Use current video time",
        [
            "Use current video time",
            "استفاده از زمان فعلی ویدیو",
            "Aktuelle Videozeit verwenden",
            "Usar el tiempo actual del vídeo",
        ],
    ),
    (
        "Generate subtitles locally",
        [
            "Generate subtitles locally",
            "ساخت زیرنویس روی این رایانه",
            "Untertitel lokal erzeugen",
            "Generar subtítulos localmente",
        ],
    ),
    (
        "Choose whisper-cli and a whisper.cpp model. Speech recognition runs locally on this PC.",
        [
            "Choose whisper-cli and a whisper.cpp model. Speech recognition runs locally on this PC.",
            "برنامهٔ whisper-cli و یک مدل whisper.cpp را انتخاب کنید. تشخیص گفتار روی همین رایانه انجام می‌شود.",
            "Wählen Sie whisper-cli und ein whisper.cpp-Modell. Die Spracherkennung läuft lokal auf diesem PC.",
            "Elige whisper-cli y un modelo de whisper.cpp. El reconocimiento de voz se ejecuta localmente en este equipo.",
        ],
    ),
    (
        "Video / audio file",
        [
            "Video / audio file",
            "فایل ویدیو / صدا",
            "Video- / Audiodatei",
            "Archivo de vídeo / audio",
        ],
    ),
    (
        "whisper-cli executable",
        [
            "whisper-cli executable",
            "فایل اجرایی whisper-cli",
            "whisper-cli-Programmdatei",
            "Ejecutable de whisper-cli",
        ],
    ),
    (
        "Whisper model",
        [
            "Whisper model",
            "مدل Whisper",
            "Whisper-Modell",
            "Modelo de Whisper",
        ],
    ),
    (
        "Output SRT",
        [
            "Output SRT",
            "فایل SRT خروجی",
            "SRT-Ausgabe",
            "SRT de salida",
        ],
    ),
    (
        "Browse…",
        [
            "Browse…",
            "مرور…",
            "Durchsuchen…",
            "Examinar…",
        ],
    ),
    (
        "Speech language",
        [
            "Speech language",
            "زبان گفتار",
            "Gesprochene Sprache",
            "Idioma del audio",
        ],
    ),
    (
        "Multilingual audio needs a multilingual model. Models ending in .en recognize English only.",
        [
            "Multilingual audio needs a multilingual model. Models ending in .en recognize English only.",
            "صدای چندزبانه به مدل چندزبانه نیاز دارد. مدل‌هایی با پسوند .en فقط انگلیسی را تشخیص می‌دهند.",
            "Mehrsprachiges Audio benötigt ein mehrsprachiges Modell. Modelle mit der Endung .en erkennen nur Englisch.",
            "El audio multilingüe necesita un modelo multilingüe. Los modelos terminados en .en solo reconocen inglés.",
        ],
    ),
    (
        "Generate SRT",
        [
            "Generate SRT",
            "ساخت SRT",
            "SRT erzeugen",
            "Generar SRT",
        ],
    ),
    (
        "Cancel transcription",
        [
            "Cancel transcription",
            "لغو تبدیل گفتار به متن",
            "Transkription abbrechen",
            "Cancelar transcripción",
        ],
    ),
    (
        "Cancelling…",
        [
            "Cancelling…",
            "در حال لغو…",
            "Wird abgebrochen…",
            "Cancelando…",
        ],
    ),
    (
        "Load generated subtitles",
        [
            "Load generated subtitles",
            "بارگذاری زیرنویس ساخته‌شده",
            "Erzeugte Untertitel laden",
            "Cargar subtítulos generados",
        ],
    ),
    (
        "The active video changed. Load these subtitles only for the matching video.",
        [
            "The active video changed. Load these subtitles only for the matching video.",
            "ویدیوی فعال عوض شده است. این زیرنویس را فقط برای ویدیوی مربوط به آن بارگذاری کنید.",
            "Das aktive Video hat sich geändert. Laden Sie diese Untertitel nur für das passende Video.",
            "El vídeo activo ha cambiado. Carga estos subtítulos solo para el vídeo correspondiente.",
        ],
    ),
    (
        "Replace subtitle file?",
        [
            "Replace subtitle file?",
            "فایل زیرنویس جایگزین شود؟",
            "Untertiteldatei ersetzen?",
            "¿Reemplazar archivo de subtítulos?",
        ],
    ),
    (
        "Extracting audio",
        [
            "Extracting audio",
            "در حال استخراج صدا",
            "Audio wird extrahiert",
            "Extrayendo audio",
        ],
    ),
    (
        "Recognizing speech",
        [
            "Recognizing speech",
            "در حال تشخیص گفتار",
            "Sprache wird erkannt",
            "Reconociendo voz",
        ],
    ),
    (
        "Saving subtitles",
        [
            "Saving subtitles",
            "در حال ذخیرهٔ زیرنویس",
            "Untertitel werden gespeichert",
            "Guardando subtítulos",
        ],
    ),
    (
        "Subtitles saved:",
        [
            "Subtitles saved:",
            "زیرنویس ذخیره شد:",
            "Untertitel gespeichert:",
            "Subtítulos guardados:",
        ],
    ),
    (
        "Shortcut already used",
        [
            "Shortcut already used",
            "این میانبر قبلاً استفاده شده است",
            "Tastenkürzel bereits belegt",
            "El atajo ya está en uso",
        ],
    ),
    (
        "Select Change, then press a key combination. Escape cancels.",
        [
            "Select Change, then press a key combination. Escape cancels.",
            "«تغییر» را انتخاب کنید، سپس ترکیب کلیدها را فشار دهید. Escape لغو می‌کند.",
            "Wählen Sie Ändern und drücken Sie eine Tastenkombination. Escape bricht ab.",
            "Selecciona Cambiar y pulsa una combinación de teclas. Escape cancela.",
        ],
    ),
    (
        "Restore default shortcuts",
        [
            "Restore default shortcuts",
            "بازگرداندن میانبرهای پیش‌فرض",
            "Standardtastenkürzel wiederherstellen",
            "Restaurar atajos predeterminados",
        ],
    ),
    (
        "Press keys…",
        [
            "Press keys…",
            "کلیدها را فشار دهید…",
            "Tasten drücken…",
            "Pulsa las teclas…",
        ],
    ),
    (
        "Change",
        [
            "Change",
            "تغییر",
            "Ändern",
            "Cambiar",
        ],
    ),
    (
        "Double click: fullscreen · Mouse wheel: volume",
        [
            "Double click: fullscreen · Mouse wheel: volume",
            "دوبار کلیک: تمام‌صفحه · چرخ ماوس: بلندی صدا",
            "Doppelklick: Vollbild · Mausrad: Lautstärke",
            "Doble clic: pantalla completa · Rueda del ratón: volumen",
        ],
    ),
    (
        "Seek forward",
        [
            "Seek forward",
            "پرش به جلو",
            "Vorspulen",
            "Avanzar",
        ],
    ),
    (
        "Seek backward",
        [
            "Seek backward",
            "پرش به عقب",
            "Zurückspulen",
            "Retroceder",
        ],
    ),
    (
        "Volume up",
        [
            "Volume up",
            "افزایش بلندی صدا",
            "Lauter",
            "Subir volumen",
        ],
    ),
    (
        "Volume down",
        [
            "Volume down",
            "کاهش بلندی صدا",
            "Leiser",
            "Bajar volumen",
        ],
    ),
    (
        "Exit fullscreen",
        [
            "Exit fullscreen",
            "خروج از تمام‌صفحه",
            "Vollbild verlassen",
            "Salir de pantalla completa",
        ],
    ),
    (
        "Jump to start",
        [
            "Jump to start",
            "رفتن به آغاز",
            "Zum Anfang springen",
            "Ir al inicio",
        ],
    ),
    (
        "Jump to end",
        [
            "Jump to end",
            "رفتن به پایان",
            "Zum Ende springen",
            "Ir al final",
        ],
    ),
    (
        "Slower",
        [
            "Slower",
            "آهسته‌تر",
            "Langsamer",
            "Más lento",
        ],
    ),
    (
        "Faster",
        [
            "Faster",
            "سریع‌تر",
            "Schneller",
            "Más rápido",
        ],
    ),
    (
        "Previous frame",
        [
            "Previous frame",
            "فریم قبلی",
            "Vorheriges Bild",
            "Fotograma anterior",
        ],
    ),
    (
        "Next frame",
        [
            "Next frame",
            "فریم بعدی",
            "Nächstes Bild",
            "Fotograma siguiente",
        ],
    ),
    (
        "Copy frame",
        [
            "Copy frame",
            "کپی فریم",
            "Bild kopieren",
            "Copiar fotograma",
        ],
    ),
    (
        "Move subtitles up",
        [
            "Move subtitles up",
            "بالا بردن زیرنویس",
            "Untertitel nach oben",
            "Subir subtítulos",
        ],
    ),
    (
        "Move subtitles down",
        [
            "Move subtitles down",
            "پایین بردن زیرنویس",
            "Untertitel nach unten",
            "Bajar subtítulos",
        ],
    ),
    (
        "Subtitles earlier",
        [
            "Subtitles earlier",
            "نمایش زودتر زیرنویس",
            "Untertitel früher",
            "Adelantar subtítulos",
        ],
    ),
    (
        "Subtitles later",
        [
            "Subtitles later",
            "نمایش دیرتر زیرنویس",
            "Untertitel später",
            "Retrasar subtítulos",
        ],
    ),
    (
        "Smaller subtitles",
        [
            "Smaller subtitles",
            "کوچک‌تر کردن زیرنویس",
            "Kleinere Untertitel",
            "Subtítulos más pequeños",
        ],
    ),
    (
        "Larger subtitles",
        [
            "Larger subtitles",
            "بزرگ‌تر کردن زیرنویس",
            "Größere Untertitel",
            "Subtítulos más grandes",
        ],
    ),
    (
        "Next file",
        [
            "Next file",
            "فایل بعدی",
            "Nächste Datei",
            "Archivo siguiente",
        ],
    ),
    (
        "Previous file",
        [
            "Previous file",
            "فایل قبلی",
            "Vorherige Datei",
            "Archivo anterior",
        ],
    ),
    (
        "Next chapter",
        [
            "Next chapter",
            "فصل بعدی",
            "Nächstes Kapitel",
            "Capítulo siguiente",
        ],
    ),
    (
        "Previous chapter",
        [
            "Previous chapter",
            "فصل قبلی",
            "Vorheriges Kapitel",
            "Capítulo anterior",
        ],
    ),
    (
        "Mini player",
        [
            "Mini player",
            "پخش‌کنندهٔ کوچک",
            "Mini-Player",
            "Minirreproductor",
        ],
    ),
    (
        "Go to time",
        [
            "Go to time",
            "رفتن به زمان",
            "Zu Zeit springen",
            "Ir a tiempo",
        ],
    ),
    (
        "Playback preferences",
        [
            "Playback preferences",
            "تنظیمات پخش",
            "Wiedergabeeinstellungen",
            "Preferencias de reproducción",
        ],
    ),
    (
        "Preferred audio languages",
        [
            "Preferred audio languages",
            "زبان‌های ترجیحی صدا",
            "Bevorzugte Audiosprachen",
            "Idiomas de audio preferidos",
        ],
    ),
    (
        "Preferred subtitle languages",
        [
            "Preferred subtitle languages",
            "زبان‌های ترجیحی زیرنویس",
            "Bevorzugte Untertitelsprachen",
            "Idiomas de subtítulos preferidos",
        ],
    ),
    (
        "Language codes in priority order, e.g. fa,en. Used for new videos.",
        [
            "Language codes in priority order, e.g. fa,en. Used for new videos.",
            "کد زبان‌ها به‌ترتیب اولویت، مانند fa,en. برای ویدیوهای جدید استفاده می‌شود.",
            "Sprachcodes in Prioritätsreihenfolge, z. B. fa,en. Gilt für neue Videos.",
            "Códigos de idioma por orden de prioridad, p. ej. fa,en. Se usan para vídeos nuevos.",
        ],
    ),
    (
        "Reconnect network streams",
        [
            "Reconnect network streams",
            "اتصال دوباره به جریان‌های شبکه",
            "Netzwerkstreams erneut verbinden",
            "Reconectar transmisiones de red",
        ],
    ),
    (
        "Network buffer (seconds)",
        [
            "Network buffer (seconds)",
            "بافر شبکه (ثانیه)",
            "Netzwerkpuffer (Sekunden)",
            "Búfer de red (segundos)",
        ],
    ),
    (
        "Network timeout (seconds)",
        [
            "Network timeout (seconds)",
            "مهلت انتظار شبکه (ثانیه)",
            "Netzwerkzeitlimit (Sekunden)",
            "Tiempo de espera de red (segundos)",
        ],
    ),
    (
        "Default apps...",
        [
            "Default apps...",
            "برنامه‌های پیش‌فرض…",
            "Standard-Apps...",
            "Aplicaciones predeterminadas...",
        ],
    ),
    (
        "File associations registered. Choose MH3 Video Player in Windows Settings.",
        [
            "File associations registered. Choose MH3 Video Player in Windows Settings.",
            "ارتباط فایل‌ها ثبت شد. MH3 Video Player را در تنظیمات ویندوز انتخاب کنید.",
            "Dateizuordnungen registriert. Wählen Sie MH3 Video Player in den Windows-Einstellungen.",
            "Asociaciones de archivos registradas. Elige MH3 Video Player en la configuración de Windows.",
        ],
    ),
    (
        "Connecting...",
        [
            "Connecting...",
            "در حال اتصال…",
            "Verbindung wird hergestellt...",
            "Conectando...",
        ],
    ),
    (
        "Buffering",
        [
            "Buffering",
            "در حال بافر کردن",
            "Puffern",
            "Almacenando en búfer",
        ],
    ),
    (
        "Reconnecting",
        [
            "Reconnecting",
            "در حال اتصال دوباره",
            "Erneute Verbindung",
            "Reconectando",
        ],
    ),
    (
        "Network playback failed",
        [
            "Network playback failed",
            "پخش از شبکه ناموفق بود",
            "Netzwerkwiedergabe fehlgeschlagen",
            "Error de reproducción de red",
        ],
    ),
    (
        "Generate subtitles locally...",
        [
            "Generate subtitles locally...",
            "ساخت زیرنویس روی این رایانه…",
            "Untertitel lokal erzeugen...",
            "Generar subtítulos localmente...",
        ],
    ),
    (
        "Synchronize subtitles...",
        [
            "Synchronize subtitles...",
            "همگام‌سازی زیرنویس…",
            "Untertitel synchronisieren...",
            "Sincronizar subtítulos...",
        ],
    ),
    (
        "Search subtitles online…",
        [
            "Search subtitles online…",
            "جست‌وجوی آنلاین زیرنویس…",
            "Untertitel online suchen…",
            "Buscar subtítulos en línea…",
        ],
    ),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_round_trip() {
        for language in Language::ALL {
            assert_eq!(Language::parse(language.tag()), Some(language));
        }
        assert_eq!(Language::parse("klingon"), None);
    }

    #[test]
    fn every_entry_has_all_four_columns() {
        for (key, row) in TABLE {
            for cell in row {
                assert!(!cell.is_empty(), "empty translation for {key}");
            }
        }
    }

    #[test]
    fn keys_are_unique() {
        let mut seen = std::collections::HashSet::new();
        for (key, _) in TABLE {
            assert!(seen.insert(*key), "duplicate translation key: {key}");
        }
    }

    #[test]
    fn persian_labels_are_shaped_for_the_renderer() {
        // One test owns the global language so parallel tests cannot race it.
        set(Language::Persian);
        let shaped = t("File");
        assert_eq!(shaped, crate::utils::text::for_ui("فایل"));
        assert_ne!(shaped, "فایل");

        set(Language::German);
        assert_eq!(t("A label nobody translated"), "A label nobody translated");
        assert_eq!(t("File"), "Datei");

        set(Language::English);
        assert_eq!(t("File"), "File");
    }

    #[test]
    fn every_persian_label_comes_out_shaped() {
        // A leftover logical-order letter (U+0600..U+06FF) means the renderer
        // would draw a disconnected glyph, so no Persian label may keep one.
        for (_, cells) in TABLE {
            let shaped = crate::utils::text::for_ui(cells[1]);
            let raw_letter = shaped
                .chars()
                .find(|ch| ch.is_alphabetic() && ('\u{0600}'..='\u{06FF}').contains(ch));
            assert_eq!(raw_letter, None, "unshaped label: {}", cells[1]);
        }
    }

    #[test]
    fn fill_keeps_placeholders_in_place() {
        // One test owns the global language so parallel tests cannot race it.
        set(Language::Persian);
        let line = fill("Seek {}", &["01:23"]);
        assert!(line.contains("01:23"), "argument lost: {line}");
        assert_eq!(line, crate::utils::text::for_ui("پرش به 01:23"));
        assert!(!line.contains('{') && !line.contains('}'));

        set(Language::English);
        assert_eq!(fill("Seek {}", &["01:23"]), "Seek 01:23");
    }

    #[test]
    fn the_language_picker_draws_every_name_shaped() {
        // The picker bypasses `t`, so it has to shape its own names; otherwise
        // `فارسی` is drawn with disconnected letters even in an English window.
        for language in Language::ALL {
            let shown = language.native_shaped();
            let raw_letter = shown
                .chars()
                .find(|ch| ch.is_alphabetic() && ('\u{0600}'..='\u{06FF}').contains(ch));
            assert_eq!(raw_letter, None, "unshaped name: {shown}");
        }
        assert!(Language::Persian
            .native_shaped()
            .chars()
            .any(|ch| ('\u{FE70}'..='\u{FEFF}').contains(&ch)));
        assert_eq!(Language::English.native_shaped(), "English");
        assert_eq!(Language::German.native_shaped(), "Deutsch");
        assert_eq!(Language::Spanish.native_shaped(), "Español");
    }
}
