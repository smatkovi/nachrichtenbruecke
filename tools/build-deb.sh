#!/bin/sh
# Packt die Bruecke in ein Harmattan-.deb.
#
#   tools/build-deb.sh            # Fassung aus Cargo.toml
#   tools/build-deb.sh 0.3        # Fassung von Hand
#
# Gebaut wird hier nichts: build/bruecke muss schon liegen (tools/build.sh).
# Die Binaerdatei ist statisch gegen musl gelinkt, deshalb keine Depends.
#
# Was NICHT mitkommt: /usr/share/accounts/services/whatsapp.service.
# Diese Datei gehoert dem Paket harbour-whatsapp (dpkg -S sagt es), und
# zwei Pakete duerfen sich eine Datei nicht teilen. Sie ist aber genau der
# Schalter, der entscheidet, ob WhatsApp an der Bruecke oder an pybridge
# haengt -- darum liegt sie als Vorlage in paket/konten/ und wird von
# /opt/bruecke/konten-umstellen.sh im Vorbeigehen umgeschrieben.
set -e
cd "$(dirname "$0")/.."

VERSION=${1:-$(sed -n 's/^version *= *"\([0-9.]*\)".*/\1/p' Cargo.toml | head -1)}
[ -n "$VERSION" ] || { echo "Fassung nicht erkannt -- als Argument angeben"; exit 1; }
[ -x build/bruecke ] || { echo "build/bruecke fehlt -- erst tools/build.sh"; exit 1; }

STAGE=build/stage
DEB=build/bruecke_${VERSION}_armel.deb

rm -rf "$STAGE"
mkdir -p "$STAGE/DEBIAN" \
         "$STAGE/opt/bruecke" \
         "$STAGE/usr/share/telepathy/managers" \
         "$STAGE/usr/share/dbus-1/services" \
         "$STAGE/usr/share/meegotouch/notifications/eventtypes" \
         "$STAGE/usr/share/accounts/services" \
         "$STAGE/usr/share/accounts/providers"

cp build/bruecke "$STAGE/opt/bruecke/bruecke"
cp paket/bruecke.manager "$STAGE/usr/share/telepathy/managers/bruecke.manager"
cp paket/org.freedesktop.Telepathy.ConnectionManager.bruecke.service \
   "$STAGE/usr/share/dbus-1/services/"
cp paket/bruecke.nachricht.conf \
   "$STAGE/usr/share/meegotouch/notifications/eventtypes/bruecke.nachricht.conf"
# Briar gehoert keinem anderen Paket, das darf mitkommen.
cp paket/konten/briar.service  "$STAGE/usr/share/accounts/services/"
cp paket/konten/briar.provider "$STAGE/usr/share/accounts/providers/"
# Die Vorlage, aus der umgestellt wird -- unter eigenem Namen, damit sie
# harbour-whatsapps Datei nicht beansprucht.
cp paket/konten/whatsapp.service "$STAGE/opt/bruecke/whatsapp.service.bruecke"
cp tools/konten-umstellen.sh "$STAGE/opt/bruecke/konten-umstellen.sh"

# Die Rechte stehen schon im tar: unter aegis scheitert ein chmod im
# postinst (siehe oe1-radio, harmattan-deb-ustar).
chmod 755 "$STAGE/opt/bruecke/bruecke" "$STAGE/opt/bruecke/konten-umstellen.sh"

cat > "$STAGE/DEBIAN/control" <<CONTROL
Package: bruecke
Version: $VERSION
Section: comm
Priority: optional
Architecture: armel
Maintainer: smatkovi
Replaces: bruecke (<< $VERSION)
Description: Nachrichtenbruecke fuer die Nachrichten-App des N9/N950
 Ein Telepathy-Verbindungsmanager, der WhatsApp, Signal, Telegram, Matrix
 und Briar in die Nachrichten-App traegt. Statisch gelinkt, ohne
 Python-Daemons.
 .
 v$VERSION: Antworten an WhatsApp-Kontakte gehen wieder (die Dienstvorlage
 zeigte auf pybridge), und ein gescheiterter Versand meldet sich statt
 lautlos zu verschwinden. Nach dem Einspielen einmal
 /opt/bruecke/konten-umstellen.sh laufen lassen.
CONTROL

cat > "$STAGE/DEBIAN/postinst" <<'POSTINST'
#!/bin/sh
# Hier wird nichts gestartet: der Sitzungsbus aktiviert die Bruecke beim
# naechsten Zugriff. Das Umstellen der Konten gehoert in die Sitzung des
# Menschen (aegis laesst aus dem postinst nicht alles zu), darum nur der
# Hinweis.
echo "Bruecke eingespielt. Einmal in der Benutzersitzung laufen lassen:"
echo "  /opt/bruecke/konten-umstellen.sh"
exit 0
POSTINST
chmod 755 "$STAGE/DEBIAN/postinst"

python3 tools/mkdeb.py "$STAGE" "$DEB"
echo "fertig: $DEB"
