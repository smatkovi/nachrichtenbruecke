#!/bin/sh
# Biegt einen Dienst von pybridge auf die Bruecke um. Auf dem Geraet, in
# der Sitzung des Menschen, laufen lassen:
#
#   /opt/bruecke/konten-umstellen.sh            # nur whatsapp
#   /opt/bruecke/konten-umstellen.sh telegram   # oder was sonst
#
# Warum ueberhaupt: welcher Verbindungsmanager ein Konto bedient, steht
# NICHT in dessen "manager=" im Keyfile, sondern in der Dienstvorlage
# /usr/share/accounts/services/<dienst>.service. Zeigt die auf pybridge,
# fordert Mission Control die Verbindung dort an -- auch bei einem Konto,
# das bruecke/whatsapp/whatsapp0 heisst. pybridge meldet seine Kanaele
# dann unter seinem fest eingebauten Konto "pybridge/whatsapp/WhatsApp0"
# an, und das gibt es nicht mehr: empfangen geht, antworten nicht.
set -e
DIENSTE=${*:-whatsapp}
V=/usr/share/accounts/services
GEAENDERT=0

for D in $DIENSTE; do
    F=$V/$D.service
    [ -f "$F" ] || { echo "$D: keine Vorlage ($F)"; continue; }
    if grep -q '"manager">bruecke<' "$F"; then
        echo "$D: zeigt schon auf die Bruecke"
        continue
    fi
    [ -f "$F.vor-bruecke" ] || sudo cp -p "$F" "$F.vor-bruecke"
    sudo sh -c "sed 's|\"manager\">pybridge<|\"manager\">bruecke<|' '$F.vor-bruecke' > '$F'"
    GEAENDERT=1
    echo "$D: umgestellt (Sicherung $F.vor-bruecke)"
done

# Mission Control liest die Vorlagen beim Start. Beenden genuegt, upstart
# holt es zurueck -- aber nur, wenn sich wirklich etwas geaendert hat: ein
# zweiter Lauf soll die Sitzung nicht grundlos durchschuetteln.
[ "$GEAENDERT" = 1 ] || { echo "nichts geaendert, Mission Control bleibt"; exit 0; }
PID=$(ps ax 2>/dev/null | sed -n 's|^ *\([0-9]*\) .*mission-control-5.*|\1|p' | head -1)
[ -n "$PID" ] && { kill "$PID"; echo "mission-control-5 beendet ($PID), startet neu"; sleep 12; }

# Und das Konto einmal anstossen -- ohne das bleibt es offline stehen.
for D in $DIENSTE; do
    for K in $(mc-tool list 2>/dev/null | grep "^bruecke/$D/"); do
        mc-tool request "$K" available >/dev/null 2>&1 || true
        echo "$K: auf verfuegbar gesetzt"
    done
done

# Die Probe: steht hier bruecke, bedient die Bruecke das Konto.
for D in $DIENSTE; do
    for K in $(mc-tool list 2>/dev/null | grep "^bruecke/$D/"); do
        P=/org/freedesktop/Telepathy/Account/$K
        echo "$K ->" $(dbus-send --session --print-reply \
            --dest=org.freedesktop.Telepathy.AccountManager "$P" \
            org.freedesktop.DBus.Properties.Get \
            string:org.freedesktop.Telepathy.Account string:Connection 2>/dev/null \
            | sed -n 's/.*object path "\(.*\)".*/\1/p')
    done
done
