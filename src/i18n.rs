//! User-interface strings for every supported language.
//!
//! English and Brazilian Portuguese are kept side by side in one table: a
//! translator cannot add or change a label in one language without seeing the
//! other. Dynamic messages live next to their static counterparts as small
//! `write_*` helpers so a new placeholder cannot drift between languages.
//!
//! Machine-facing output (`--headless` status lines, CLI diagnostics) stays in
//! English; this module covers the graphical interface only.

use std::fmt;

use crate::config::IpVersion;

/// UI language selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    /// English.
    En,
    /// Brazilian Portuguese.
    PtBr,
}

impl Default for Lang {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl Lang {
    /// Default language compiled into this build.
    ///
    /// Defaults to English unless the `default-ptbr` feature is enabled. The
    /// language menu and `--lang` still select either language at runtime.
    pub const DEFAULT: Self = if cfg!(feature = "default-ptbr") {
        Self::PtBr
    } else {
        Self::En
    };

    /// Parse a `--lang` value or settings label (ASCII case-insensitive).
    pub fn parse(value: &str) -> Option<Self> {
        if value.eq_ignore_ascii_case("en") || value.eq_ignore_ascii_case("english") {
            Some(Self::En)
        } else if value.eq_ignore_ascii_case("ptbr")
            || value.eq_ignore_ascii_case("pt-br")
            || value.eq_ignore_ascii_case("pt_br")
            || value.eq_ignore_ascii_case("portuguese")
        {
            Some(Self::PtBr)
        } else {
            None
        }
    }

    /// Stable lowercase identifier used by the CLI.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::PtBr => "ptbr",
        }
    }

    /// Endonym shown in the settings dropdown.
    pub const fn label(self) -> &'static str {
        match self {
            Self::En => "English",
            Self::PtBr => "Português (BR)",
        }
    }

    /// The other language, used by keyboard cycling and tests.
    pub const fn toggled(self) -> Self {
        match self {
            Self::En => Self::PtBr,
            Self::PtBr => Self::En,
        }
    }
}

/// One user-visible string in both supported languages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Text {
    /// English text.
    pub en: &'static str,
    /// Brazilian Portuguese text.
    pub ptbr: &'static str,
}

impl Text {
    /// Define a pair. Both values are required, so a missing translation is a
    /// compile error at the declaration site.
    pub const fn new(en: &'static str, ptbr: &'static str) -> Self {
        Self { en, ptbr }
    }

    /// The text for `lang`.
    pub const fn get(self, lang: Lang) -> &'static str {
        match lang {
            Lang::En => self.en,
            Lang::PtBr => self.ptbr,
        }
    }
}

/// Declare the bilingual string table.
macro_rules! texts {
    ($($name:ident = ($en:literal, $ptbr:literal)),* $(,)?) => {
        $(pub const $name: Text = Text::new($en, $ptbr);)*

        #[cfg(test)]
        const ALL_TEXTS: &[(&str, Text)] = &[
            $((stringify!($name), $name)),*
        ];
    };
}

texts! {
    // Header controls.
    PAUSE = ("Pause", "Pausar"),
    RESUME = ("Resume", "Retomar"),
    HELP = ("Help", "Ajuda"),

    // Statistics table.
    COL_ID = ("IP, PTR, ASN", "IP, PTR, ASN"),
    COL_HOP = ("#", "#"),
    COL_IP = ("IP", "IP"),
    COL_PTR = ("PTR", "PTR"),
    COL_ASN = ("ASN", "ASN"),
    COL_SENT = ("Sent", "Enviados"),
    COL_LOST_PACKETS = ("LostP", "Perdidos"),
    COL_LOSS = ("Lost%", "Perda%"),
    COL_AVG = ("Avg", "Méd"),
    COL_MIN = ("Min", "Mín"),
    COL_MAX = ("Max", "Máx"),
    COL_STDEV = ("StDev", "Desvio"),
    COL_JITTER = ("Jitter", "Jitter"),

    // Empty/staging messages shared by the table and the graph.
    TARGET_PLACEHOLDER = ("target", "alvo"),
    WAITING_ROUTE = ("Waiting for route data", "Aguardando dados da rota"),
    WAITING_DATA = ("Waiting for data", "Aguardando dados"),
    REPLAY_EMPTY = ("Replay contains no samples", "A reprodução não contém amostras"),
    MONITORING_STOPPED = ("Monitoring stopped", "Monitoramento parado"),
    TRACING_ROUTE = ("Tracing route...", "Rastreando a rota..."),
    NO_TARGET_ROUTE = ("No target route yet", "Ainda sem rota até o alvo"),
    WAITING_FIRST_REPLY = ("Waiting for first reply", "Aguardando a primeira resposta"),
    NO_SAMPLES_RANGE = ("No samples in this time range", "Sem amostras neste intervalo"),

    // Graph chrome and hover tooltip.
    ZOOM_BADGE = ("ZOOM", "ZOOM"),
    FOCUS_BADGE = ("FOCUS", "FOCO"),
    RESET = ("Reset", "Redefinir"),
    NO_SAMPLES = ("no samples", "sem amostras"),

    // Help overlay.
    HELP_TITLE = ("MTRgraph", "MTRgraph"),
    HELP_SPACE = ("Pause or resume monitoring", "Pausar ou retomar o monitoramento"),
    HELP_RESET = ("Reset both graphs to the last timeframe", "Redefinir os dois gráficos para o último intervalo"),
    HELP_TIMEFRAMES = ("Select the 1m / 5m / 1h / 6h / 24h / 7d timeframe", "Selecionar o intervalo de 1m / 5m / 1h / 6h / 24h / 7d"),
    HELP_THEME = ("Toggle dark / light theme", "Alternar tema escuro / claro"),
    HELP_CLOSE = ("Close the current tab", "Fechar a aba atual"),
    HELP_INTERVAL = ("Adjust sampling interval", "Ajustar o intervalo de amostragem"),
    HELP_FOCUS = ("Focus the new-host field", "Focar o campo de novo host"),
    HELP_SCROLL = ("Move hop focus and scroll it into view", "Mover o foco do salto e rolar até ele"),
    HELP_DRAG = ("Brush-zoom or pan the timeline graph", "Arraste para ampliar ou mover o gráfico da linha do tempo"),
    HELP_UNITS = ("Units: RTT in milliseconds, loss in percent.", "Unidades: RTT em milissegundos, perda em porcentagem."),
    HELP_ICMP = ("ICMP caveat: routers may deprioritize replies, so intermediate-hop loss is not necessarily end-to-end loss. Only the target lane measures target reachability. Replay is read-only; demo sessions are synthetic.", "Aviso ICMP: roteadores podem dar menos prioridade às respostas, então a perda em saltos intermediários não é necessariamente perda de ponta a ponta. Somente o salto do alvo mede o alcance do alvo. A reprodução é somente leitura; sessões de demonstração são sintéticas."),

    // Settings popover.
    SETTINGS = ("Settings", "Configurações"),
    FONT_SIZE = ("Font size", "Tamanho da fonte"),
    FONT_UNIT = ("px  (8-32, Enter)", "px  (8-32, Enter)"),
    ZOOM = ("UI scale", "Escala da interface"),
    THEME = ("Theme", "Tema"),
    IP_PROTOCOL = ("IP protocol", "Protocolo IP"),
    IP_AUTO = ("Auto", "Automático"),
    IP_V4 = ("IPv4", "IPv4"),
    IP_V6 = ("IPv6", "IPv6"),
    LANGUAGE = ("Language", "Idioma"),
    RESTORE_DEFAULTS = ("Restore defaults", "Restaurar padrões"),

    // Probe controls and hop context menu / WHOIS.
    PACKET_SIZE_TIP = ("ICMP payload size (16-1472 B): click to edit or scroll", "Tamanho do pacote ICMP (16-1472 B): clique para editar ou role"),
    DSCP_TIP = ("DSCP / ToS (0-63): click to edit or scroll", "DSCP / ToS (0-63): clique para editar ou role"),
    CTX_COPY_IP = ("Copy IP", "Copiar IP"),
    CTX_COPY_PTR = ("Copy PTR", "Copiar PTR"),
    CTX_COPY_ASN = ("Copy ASN", "Copiar ASN"),
    CTX_COPY_ROW = ("Copy hop row", "Copiar linha do salto"),
    CTX_COPY_TABLE = ("Copy MTR table", "Copiar tabela MTR"),
    CTX_WHOIS = ("WHOIS lookup", "Consulta WHOIS"),
    CTX_FOCUS_HOP = ("Focus this hop", "Focar este salto"),
    CTX_SHOW_ALL_HOPS = ("Show all hops", "Mostrar todos os saltos"),
    WHOIS_TITLE = ("WHOIS", "WHOIS"),
    WHOIS_LOADING = ("Querying WHOIS...", "Consultando WHOIS..."),
    WHOIS_COPY_ALL = ("Copy all", "Copiar tudo"),

    // Host entry and launcher.
    INPUT_PLACEHOLDER = ("Add new host", "Adicionar novo host"),
    INPUT_UNAVAILABLE = ("host entry unavailable", "entrada de host indisponível"),
    LAUNCHER_SUBTITLE = ("Network Path & Latency Monitor", "Monitor de Caminho e Latência de Rede"),
    LAUNCHER_DESCRIPTION = ("Continuously trace every hop's latency, packet loss, and route changes.", "Acompanhe latência, perda e mudanças de rota em cada salto."),
    LAUNCHER_ENTER = ("Type a hostname, IPv4, or IPv6 above to start monitoring.", "Digite um host, IPv4 ou IPv6 acima para iniciar o monitoramento."),
    LAUNCHER_CLICK = ("Select any hop in the table to focus its full graph.", "Selecione um salto na tabela para focar o gráfico completo dele."),
    LAUNCHER_DRAG = ("Drag on the main graph to focus and zoom; click graph to reset.", "Arraste no gráfico principal para focar e ampliar; clique para redefinir."),
    LAUNCHER_HELP = ("Open keyboard shortcuts and controls at any time.", "Abra os atalhos de teclado e controles a qualquer momento."),
    LAUNCHER_FOOTNOTE = ("Memory-only by default; up to 8 concurrent host tabs.", "Somente em memória por padrão; até 8 abas de hosts simultâneas."),
    LAUNCHER_DISABLED = ("Host entry is disabled for this session.", "A entrada de host está desativada nesta sessão."),
    MTR_VIEW = ("MTR", "MTR"),

    // Input validation and transient status.
    INPUT_ASCII_ONLY = ("host entry accepts ASCII only", "a entrada de host aceita apenas ASCII"),
    INPUT_NO_SPACES = ("host must not contain spaces or control characters", "o host não pode conter espaços ou caracteres de controle"),
    INPUT_CHARSET = ("host accepts letters, digits, '.', ':', '-', and '_' only", "o host aceita apenas letras, dígitos, '.', ':', '-' e '_'"),
    INPUT_TOO_LONG = ("host is limited to 253 characters", "o host é limitado a 253 caracteres"),
    INPUT_FACTORY_MISSING = ("host entry is unavailable in this session", "a entrada de host está indisponível nesta sessão"),
    DEFERRED_THREAD_FAILED = ("cannot create the monitor startup thread", "não foi possível criar a thread de inicialização do monitor"),
    DEFERRED_STOPPED = ("monitor was stopped before it started", "o monitor foi parado antes de iniciar"),
    DEFERRED_PANICKED = ("monitor startup panicked", "a inicialização do monitor falhou inesperadamente"),
    TAB_LIMIT = ("tab limit reached (8 hosts maximum)", "limite de abas atingido (máximo de 8 hosts)"),
    ENTER_HOST = ("enter a hostname, IPv4, or IPv6 address", "digite um nome de host, IPv4 ou IPv6"),
    PAUSED_MONITORING = ("paused monitoring", "monitoramento pausado"),
    RESUMED_MONITORING = ("resumed monitoring", "monitoramento retomado"),
    SETTINGS_RESET = ("settings restored to defaults", "configurações restauradas para o padrão"),
    REPLAY_READ_ONLY = ("replay is read-only", "a reprodução é somente leitura"),
    HOST_FALLBACK = ("host", "alvo"),

    // Target validation reasons.
    TARGET_EMPTY = ("empty", "vazio"),
    TARGET_TOO_LONG = ("longer than 253 bytes", "mais de 253 bytes"),
    TARGET_NOT_ASCII = ("must be ASCII", "deve ser ASCII"),
    TARGET_LEADING_DASH = ("must not start with '-'", "não pode começar com '-'"),
    TARGET_EMPTY_HOSTNAME = ("empty hostname", "nome de host vazio"),
    TARGET_CHARSET = ("only ASCII letters, digits, '.', ':', '-', and '_' are allowed", "apenas letras ASCII, dígitos, '.', ':', '-' e '_' são permitidos"),
    TARGET_EMPTY_LABEL = ("empty hostname label", "rótulo de host vazio"),
    TARGET_LABEL_TOO_LONG = ("hostname label longer than 63 bytes", "rótulo de host com mais de 63 bytes"),
    TARGET_LABEL_DASH = ("hostname labels must not start or end with '-'", "rótulos de host não podem começar ou terminar com '-'"),
}

/// Write `Resolving <target>...` without allocating.
pub fn write_resolving(out: &mut impl fmt::Write, lang: Lang, target: &str) {
    let _ = match lang {
        Lang::En => write!(out, "Resolving {target}..."),
        Lang::PtBr => write!(out, "Resolvendo {target}..."),
    };
}

/// Write `transport: <transport>` without allocating.
pub fn write_transport(out: &mut impl fmt::Write, lang: Lang, transport: &str) {
    let _ = match lang {
        Lang::En => write!(out, "transport: {transport}"),
        Lang::PtBr => write!(out, "transporte: {transport}"),
    };
}

/// Write an error that will be retried without allocating.
pub fn write_error_retry(out: &mut impl fmt::Write, lang: Lang, error: &str) {
    let _ = match lang {
        Lang::En => write!(out, "error: {error}; retrying"),
        Lang::PtBr => write!(out, "erro: {error}; tentando novamente"),
    };
}

/// Write a terminal error without allocating.
pub fn write_error(out: &mut impl fmt::Write, lang: Lang, error: &str) {
    let _ = match lang {
        Lang::En => write!(out, "error: {error}"),
        Lang::PtBr => write!(out, "erro: {error}"),
    };
}

/// Write `Hop <ttl>` without allocating.
pub fn write_hop(out: &mut impl fmt::Write, lang: Lang, ttl: u8) {
    let _ = match lang {
        Lang::En => write!(out, "Hop {ttl}"),
        Lang::PtBr => write!(out, "Salto {ttl}"),
    };
}

/// Write `hops <first>-<last> of <total>` without allocating.
pub fn write_hops_range(
    out: &mut impl fmt::Write,
    lang: Lang,
    first: usize,
    last: usize,
    total: usize,
) {
    let _ = match lang {
        Lang::En => write!(out, "hops {first}-{last} of {total}"),
        Lang::PtBr => write!(out, "saltos {first}-{last} de {total}"),
    };
}

/// Write an aggregated latency range with its average (values in tenths of a ms).
pub fn write_latency_avg(
    out: &mut impl fmt::Write,
    lang: Lang,
    min_tenths: u64,
    max_tenths: u64,
    avg_tenths: u64,
) {
    let (min_w, min_d) = (min_tenths / 10, min_tenths % 10);
    let (max_w, max_d) = (max_tenths / 10, max_tenths % 10);
    let (avg_w, avg_d) = (avg_tenths / 10, avg_tenths % 10);
    let _ = match lang {
        Lang::En => write!(
            out,
            "{min_w}.{min_d}-{max_w}.{max_d} ms (avg {avg_w}.{avg_d})"
        ),
        Lang::PtBr => write!(
            out,
            "{min_w}.{min_d}-{max_w}.{max_d} ms (méd {avg_w}.{avg_d})"
        ),
    };
}

/// Write a one-decimal loss percentage.
pub fn write_loss(out: &mut impl fmt::Write, lang: Lang, percent: f64) {
    let _ = match lang {
        Lang::En => write!(out, "{percent:.1}% loss"),
        Lang::PtBr => write!(out, "{percent:.1}% de perda"),
    };
}

/// `monitoring <host>` for a transient status line.
pub fn monitoring(lang: Lang, host: &str) -> String {
    match lang {
        Lang::En => format!("monitoring {host}"),
        Lang::PtBr => format!("monitorando {host}"),
    }
}

/// `cannot monitor <host>: <error>` for an input error.
pub fn cannot_monitor(lang: Lang, host: &str, error: &str) -> String {
    match lang {
        Lang::En => format!("cannot monitor {host}: {error}"),
        Lang::PtBr => format!("não foi possível monitorar {host}: {error}"),
    }
}

/// `interval set to <ms> ms` for a transient status line.
pub fn interval_set(lang: Lang, millis: u64) -> String {
    match lang {
        Lang::En => format!("interval set to {millis} ms"),
        Lang::PtBr => format!("intervalo definido para {millis} ms"),
    }
}

/// `interval change failed: <error>` for a transient status line.
pub fn interval_failed(lang: Lang, error: &str) -> String {
    match lang {
        Lang::En => format!("interval change failed: {error}"),
        Lang::PtBr => format!("falha ao alterar o intervalo: {error}"),
    }
}

/// `screenshot written: <path>` for a transient status line.
pub fn screenshot_written(lang: Lang, path: &str) -> String {
    match lang {
        Lang::En => format!("screenshot written: {path}"),
        Lang::PtBr => format!("captura salva: {path}"),
    }
}

/// `screenshot failed: <error>` for a transient status line.
pub fn screenshot_failed(lang: Lang, error: &str) -> String {
    match lang {
        Lang::En => format!("screenshot failed: {error}"),
        Lang::PtBr => format!("falha na captura: {error}"),
    }
}

/// `recording stopped: <error>` for a transient error toast.
pub fn recording_stopped(lang: Lang, error: &str) -> String {
    match lang {
        Lang::En => format!("recording stopped: {error}"),
        Lang::PtBr => format!("gravação interrompida: {error}"),
    }
}

/// Localized label for an [`IpVersion`] setting.
pub const fn ip_version_label(version: IpVersion, lang: Lang) -> &'static str {
    match version {
        IpVersion::Auto => IP_AUTO.get(lang),
        IpVersion::V4 => IP_V4.get(lang),
        IpVersion::V6 => IP_V6.get(lang),
    }
}

/// `packet size set to <bytes> B` for a transient status line.
pub fn packet_size_set(lang: Lang, bytes: u16) -> String {
    match lang {
        Lang::En => format!("packet size set to {bytes} B"),
        Lang::PtBr => format!("tamanho do pacote definido para {bytes} B"),
    }
}

/// `DSCP set to <dscp> (ToS 0xXX)` for a transient status line.
pub fn dscp_set(lang: Lang, dscp: u8) -> String {
    let tos = dscp << 2;
    match lang {
        Lang::En => format!("DSCP set to {dscp} (ToS 0x{tos:02X})"),
        Lang::PtBr => format!("DSCP definido para {dscp} (ToS 0x{tos:02X})"),
    }
}

/// `copied: <preview>` for a transient status line.
pub fn copied_status(lang: Lang, text: &str) -> String {
    let preview: String = text
        .lines()
        .next()
        .unwrap_or(text)
        .chars()
        .take(48)
        .collect();
    match lang {
        Lang::En => format!("copied: {preview}"),
        Lang::PtBr => format!("copiado: {preview}"),
    }
}

/// `replay error: <error>` for a transient error toast.
pub fn replay_error(lang: Lang, error: &str) -> String {
    match lang {
        Lang::En => format!("replay error: {error}"),
        Lang::PtBr => format!("erro de reprodução: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_pair_has_both_languages() {
        assert!(!ALL_TEXTS.is_empty());
        for &(name, pair) in ALL_TEXTS {
            assert!(!pair.en.trim().is_empty(), "{name}.en is empty");
            assert!(!pair.ptbr.trim().is_empty(), "{name}.ptbr is empty");
        }
        assert_ne!(PAUSE.en, PAUSE.ptbr);
        assert_eq!(LANGUAGE.get(Lang::En), "Language");
        assert_eq!(LANGUAGE.get(Lang::PtBr), "Idioma");
        assert_eq!(ZOOM.get(Lang::En), "UI scale");
        assert_eq!(HELP_TITLE.get(Lang::PtBr), "MTRgraph");
    }

    #[test]
    fn language_names_round_trip() {
        assert_eq!(Lang::default(), Lang::DEFAULT);
        assert_eq!(Lang::parse("en"), Some(Lang::En));
        assert_eq!(Lang::parse("ptbr"), Some(Lang::PtBr));
        assert_eq!(Lang::parse("pt-BR"), Some(Lang::PtBr));
        assert_eq!(Lang::parse("fr"), None);
        assert_eq!(Lang::En.label(), "English");
        assert_eq!(Lang::PtBr.label(), "Português (BR)");
        assert!(Lang::PtBr.label().contains('\u{ea}'));
        assert_eq!(Lang::En.toggled(), Lang::PtBr);
        assert_eq!(Lang::PtBr.as_str(), "ptbr");
    }

    #[test]
    fn dynamic_helpers_localize() {
        let mut out = String::new();
        write_resolving(&mut out, Lang::PtBr, "example.com");
        assert_eq!(out, "Resolvendo example.com...");
        out.clear();
        write_loss(&mut out, Lang::PtBr, 12.34);
        assert_eq!(out, "12.3% de perda");
        out.clear();
        write_hops_range(&mut out, Lang::PtBr, 1, 8, 30);
        assert_eq!(out, "saltos 1-8 de 30");
        assert_eq!(monitoring(Lang::En, "host"), "monitoring host");
        assert_eq!(
            cannot_monitor(Lang::PtBr, "host", "erro"),
            "não foi possível monitorar host: erro"
        );
    }
}
