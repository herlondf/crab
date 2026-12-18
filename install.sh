#!/bin/sh
# Instala (ou atualiza) o Crab no Linux, para o usuário atual:
#
#   curl -fsSL https://raw.githubusercontent.com/herlondf/crab/main/install.sh | sh
#
# Baixa a última release, confere com o SHA256SUMS, roda `crab install` (copia para
# ~/.local/bin, põe no menu de aplicativos e liga o serviço) e instala o GStreamer do PipeWire
# (para mostrar a tela no servidor) se faltar. Só esse último passo pede senha (sudo).
#
# Opções (variáveis de ambiente):
#   CRAB_VERSION=v0.12.0   uma versão específica (padrão: a mais nova)
#   CRAB_SEM_TELA=1        não instala o GStreamer

set -eu

REPO="herlondf/crab"
ASSET="crab-linux-x86_64.tar.gz"

info() { printf '\033[1;31m🦀\033[0m %s\n' "$*"; }
aviso() { printf '\033[1;33m!\033[0m %s\n' "$*" >&2; }
erro() {
    printf '\033[1;31mErro:\033[0m %s\n' "$*" >&2
    exit 1
}

[ "$(uname -s)" = Linux ] || erro "este script é para Linux (no Windows, use o instalador .exe da release)"
case "$(uname -m)" in
x86_64 | amd64) ;;
*) erro "só há pacote para x86_64 (este computador é $(uname -m))" ;;
esac
[ "$(id -u)" != 0 ] || erro "rode como o seu usuário, sem sudo (o Crab é instalado só para você)"

baixar() { # url destino
    if command -v curl >/dev/null 2>&1; then
        curl -fsSL "$1" -o "$2"
    elif command -v wget >/dev/null 2>&1; then
        wget -qO "$2" "$1"
    else
        erro "precisa do curl ou do wget"
    fi
}

if [ -n "${CRAB_VERSION:-}" ]; then
    base="https://github.com/$REPO/releases/download/$CRAB_VERSION"
else
    base="https://github.com/$REPO/releases/latest/download"
fi

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT INT TERM

info "Baixando o Crab ${CRAB_VERSION:-(versão mais nova)}…"
baixar "$base/$ASSET" "$tmp/$ASSET" || erro "não deu para baixar $base/$ASSET"
baixar "$base/SHA256SUMS" "$tmp/SHA256SUMS" || erro "não deu para baixar o SHA256SUMS"

info "Conferindo o arquivo…"
(cd "$tmp" && grep " $ASSET\$" SHA256SUMS | sha256sum -c --quiet -) ||
    erro "o arquivo baixado não confere com o SHA256SUMS; nada foi instalado"

tar xzf "$tmp/$ASSET" -C "$tmp"
info "Instalando…"
"$tmp/crab" install

# GNOME antigo não tem o recurso do portal que o Crab usa para o teclado e o mouse.
if command -v gnome-shell >/dev/null 2>&1; then
    v=$(gnome-shell --version 2>/dev/null | grep -oE '[0-9]+' | head -n1 || true)
    if [ -n "$v" ] && [ "$v" -lt 46 ]; then
        aviso "GNOME $v: o Crab precisa do GNOME 46 ou mais novo para receber o teclado e o mouse."
    fi
fi

# GStreamer do PipeWire, para mostrar a tela deste computador no servidor.
if [ "${CRAB_SEM_TELA:-0}" != 1 ]; then
    if command -v gst-inspect-1.0 >/dev/null 2>&1 &&
        gst-inspect-1.0 pipewiresrc >/dev/null 2>&1 &&
        gst-inspect-1.0 jpegenc >/dev/null 2>&1 &&
        gst-inspect-1.0 pulsesrc >/dev/null 2>&1 &&
        command -v pactl >/dev/null 2>&1; then
        :
    else
        sudo=""
        [ "$(id -u)" = 0 ] || sudo="sudo"
        if command -v apt-get >/dev/null 2>&1; then
            pkgs="gstreamer1.0-pipewire gstreamer1.0-plugins-good gstreamer1.0-plugins-base gstreamer1.0-tools pulseaudio-utils"
            cmd="$sudo apt-get install -y $pkgs"
        elif command -v dnf >/dev/null 2>&1; then
            pkgs="pipewire-gstreamer gstreamer1-plugins-good gstreamer1-plugins-base gstreamer1 pulseaudio-utils"
            cmd="$sudo dnf install -y $pkgs"
        elif command -v zypper >/dev/null 2>&1; then
            pkgs="pipewire-gstreamer gstreamer-plugins-good gstreamer-plugins-base gstreamer-utils pulseaudio-utils"
            cmd="$sudo zypper --non-interactive install $pkgs"
        elif command -v pacman >/dev/null 2>&1; then
            pkgs="gst-plugin-pipewire gst-plugins-good gst-plugins-base gstreamer libpulse"
            cmd="$sudo pacman -S --needed --noconfirm $pkgs"
        else
            cmd=""
        fi
        if [ -n "$cmd" ]; then
            info "Instalando o GStreamer e o pactl (tela e som no servidor; pede a senha)…"
            # Lido do terminal: o script pode estar vindo por um pipe (curl | sh).
            if sh -c "$cmd" </dev/tty; then
                :
            else
                aviso "não deu para instalar o GStreamer. Sem ele, só a tela não vai para o servidor. Rode depois: $cmd"
            fi
        else
            aviso "instale o GStreamer com o plugin do PipeWire (pipewiresrc) para mostrar a tela no servidor"
        fi
    fi
fi

echo
info "Pronto. Abra o Crab pelo menu de aplicativos (busque por \"crab\")."
echo "   Na primeira vez o sistema pede permissão para controlar o teclado e o mouse: aceite."
echo "   O servidor mostra um código de 6 dígitos para confirmar o pareamento."
echo "   Para ver a tela deste computador no servidor: Preferências → Mostrar a tela deste computador no servidor."
echo "   Para usar o som e o microfone do servidor: Preferências → Usar o som e o microfone do servidor."
if command -v gnome-shell >/dev/null 2>&1; then
    echo "   GNOME: para o ícone na bandeja, ative a extensão AppIndicator (gnome-shell-extension-appindicator)."
fi
