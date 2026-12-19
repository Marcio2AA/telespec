# Pacote do Fedora para o TeleSpec, com o mpv e o ffmpeg do sistema.
# Compile com packaging/fedora/build.sh (contêiner podman, ou o job "Fedora" do CI; precisa de rede para o cargo e o bgutil).
# O app da Kick embutido vem de TELESPEC_KICK_CLIENT_ID/SECRET no ambiente (fora do git).
%global debug_package %{nil}
# o deno, o bgutil e o yt-dlp vão como vieram: sem strip, sem compilar .py e sem dependências tiradas deles
%global __strip /usr/bin/true
%global __brp_python_bytecompile %{nil}
%global __brp_mangle_shebangs_exclude_from ^/usr/lib/telespec/
%global __requires_exclude_from ^/usr/lib/telespec/
%global __provides_exclude_from ^/usr/lib/telespec/
%global _build_id_links none

Name:           telespec
Version:        1.0.8
Release:        1%{?dist}
Summary:        Player nativo de lives da Twitch, da Kick e do YouTube
License:        LicenseRef-custom
URL:            https://github.com/Marcio2AA/telespec-releases
Source0:        %{name}-%{version}.tar.gz
ExclusiveArch:  x86_64

BuildRequires:  cargo
BuildRequires:  rust
BuildRequires:  gcc
BuildRequires:  gcc-c++
BuildRequires:  mpv-devel
BuildRequires:  fontconfig-devel
BuildRequires:  libxkbcommon-devel
BuildRequires:  desktop-file-utils
BuildRequires:  curl
BuildRequires:  unzip
BuildRequires:  python3

# o libmpv.so.2 (pacote mpv-libs) entra sozinho, pela ligação do binário, e traz o ffmpeg do sistema;
# estas são abertas só em execução, e o rpm não as vê
Requires:       polkit
Requires:       libglvnd-egl
Requires:       libglvnd-gles
Requires:       libwayland-client
Requires:       libwayland-cursor
Requires:       libwayland-egl
Requires:       libxkbcommon
Requires:       libxkbcommon-x11
Requires:       libX11
Requires:       libXcursor
Requires:       libXi
# ffmpeg de linha de comando (o yt-dlp usa); ffmpeg-free ou o do RPM Fusion
Recommends:     /usr/bin/ffmpeg
# vainfo: é por ele que o app sabe se a placa decodifica AV1
Recommends:     libva-utils

%description
Player nativo de lives da Twitch, da Kick e do YouTube (Rust + Slint), que usa o mpv e o ffmpeg do
Fedora. Quase todas as lives são H.264: para o decodificador completo e a decodificação na placa de
vídeo, instale ffmpeg-libs e mesa-va-drivers-freeworld do RPM Fusion.

%prep
%autosetup

%build
cargo build --release --locked
packaging/bgutil/preparar.sh "$PWD/bgutil" x86_64-unknown-linux-gnu
# yt-dlp oficial: o do Fedora vem sem os scripts (yt-dlp-ejs) que resolvem o desafio em JavaScript do
# YouTube, e sem eles não há vídeo quando o YouTube exige login
_u=https://github.com/yt-dlp/yt-dlp/releases/latest/download
curl -fsSLO "$_u/yt-dlp_linux" && curl -fsSLO "$_u/SHA2-256SUMS"
grep ' yt-dlp_linux$' SHA2-256SUMS | sha256sum -c -

%install
install -Dm755 target/release/telespec %{buildroot}%{_bindir}/telespec
install -dm755 %{buildroot}/usr/lib/telespec
cp -a bgutil %{buildroot}/usr/lib/telespec/
install -m755 yt-dlp_linux %{buildroot}/usr/lib/telespec/yt-dlp
chmod -R u+rwX,go+rX,go-w %{buildroot}/usr/lib/telespec
install -Dm644 packaging/telespec.svg %{buildroot}%{_datadir}/icons/hicolor/scalable/apps/telespec.svg
install -Dm644 packaging/telespec.desktop %{buildroot}%{_datadir}/applications/telespec.desktop

%check
desktop-file-validate %{buildroot}%{_datadir}/applications/telespec.desktop

%files
%{_bindir}/telespec
/usr/lib/telespec/
%{_datadir}/applications/telespec.desktop
%{_datadir}/icons/hicolor/scalable/apps/telespec.svg
