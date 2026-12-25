# qed on NixOS: the .deb of a release, adapted to NixOS's own libraries. Nothing is compiled.
#
#   nix-build                      try it: ./result/bin/qed
#   nix-env -f . -i                install it for this user (or: nix-env -f ~/dev/qed -i)
#   nix-env -e qed                 remove it
#
# qed's own updater can't replace it here, as the Nix store is read-only. For a new release, change
# version and hash (nix-prefetch-url URL, then nix-hash --to-sri --type sha256 HASH) and install again.
{ pkgs ? import <nixpkgs> { } }:

pkgs.stdenvNoCC.mkDerivation rec {
  pname = "qed";
  version = "0.22.1";

  src = pkgs.fetchurl {
    url = "https://github.com/informatom/qed/releases/download/v${version}/qed_${version}_amd64.deb";
    hash = "sha256-hGV6sTtPO8dIiOYM7cUwcfqVkzixNM48pJmEHpamKOE=";
  };

  nativeBuildInputs = with pkgs; [ dpkg autoPatchelfHook wrapGAppsHook3 ];

  buildInputs = with pkgs; [
    webkitgtk_4_1
    gtk3
    libsoup_3
    glib
    gdk-pixbuf
    cairo
    dbus
    stdenv.cc.cc.lib
    glib-networking # https in the preview
    gsettings-desktop-schemas
  ] ++ (with gst_all_1; [ gstreamer gst-plugins-base gst-plugins-good gst-libav ]); # audio in the preview

  unpackPhase = "dpkg-deb -x $src .";
  dontConfigure = true;
  dontBuild = true;

  installPhase = ''
    runHook preInstall
    mkdir -p $out
    cp -r usr/* $out/
    runHook postInstall
  '';

  meta = {
    description = "Websites and podcast sites, without programming";
    homepage = "https://github.com/informatom/qed";
    license = pkgs.lib.licenses.gpl3Plus;
    platforms = [ "x86_64-linux" ];
    mainProgram = "qed";
  };
}
