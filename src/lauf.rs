//! Die Schleife einer Verbindung: sie haelt alles zusammen.

use std::collections::HashMap;
use std::sync::Arc;

use tokio::sync::{mpsc, Mutex};
use zbus::object_server::SignalEmitter;

use crate::hintergrund::Hintergrund;
use crate::kanal::{Kanal, KanalZustand, Text};
use crate::verbindung::{Anfragen, Auftrag, GeteilterZustand, Verbindung};
use crate::{
    GRIFF_KONTAKT, GRUND_GEWOLLT, GRUND_KEINER, GRUND_NETZ, IF_KANAL, STATUS_GETRENNT,
    STATUS_VERBINDET, STATUS_VERBUNDEN,
};

/// Channel_Text_Send_Error: 0 ist unbekannt, 1 heisst "offline".
const FEHLER_UNBEKANNT: u32 = 0;
const FEHLER_OFFLINE: u32 = 1;

pub struct Lauf {
    pub bus: zbus::Connection,
    pub z: GeteilterZustand,
    pub auftraege: mpsc::UnboundedReceiver<Auftrag>,
    pub kanal_wuensche: mpsc::UnboundedReceiver<(u32, bool)>,
    pub senden_an: mpsc::UnboundedSender<Auftrag>,
    /// Kanalpfad -> Zustand, damit Nachrichten dorthin finden.
    pub kanalzustaende: HashMap<u32, Arc<Mutex<KanalZustand>>>,
    /// Die sichtbaren Meldungen; None, wenn der Meldungsdienst fehlt.
    pub melder: Option<crate::meldung::Melder>,
    /// Kanaele, die sich als gelesen melden.
    pub gelesen_an: mpsc::UnboundedSender<String>,
    pub gelesen: mpsc::UnboundedReceiver<String>,
}

impl Lauf {
    pub async fn laufen(mut self) {
        let protokoll = self.z.lock().await.protokoll.clone();
        let mut hintergrund: Option<Hintergrund> = None;
        let mut namen: HashMap<String, String> = HashMap::new();

        // Der Verbindungsversuch laeuft daneben, nicht in der Schleife.
        //
        // Vorher stand er mitten im Auftragszweig, und das kostete die
        // Bruecke die Hoerfaehigkeit: `Hintergrund::oeffnen` wartet bis
        // zu 30 s auf den Socket des Daemons, die Chatliste danach noch
        // bis zu 24 s. So lange nahm die Schleife *keinen* weiteren
        // Auftrag an -- auch kein `Trennen`. Wer in dieser Zeit das
        // Konto abschaltete, sah nichts geschehen; abschalten ging erst,
        // wenn das Konto einmal durchverbunden war. Genau darueber hat
        // sich am 17.10.2026 der Mensch beschwert.
        //
        // Jetzt traegt ein Faden den Versuch, und sein Ergebnis kommt
        // ueber diesen Kanal zurueck. `Trennen` bricht ihn ab.
        type Ergebnis = Result<(Hintergrund, String, HashMap<String, String>), String>;
        let (fertig_an, mut fertig_von) = mpsc::unbounded_channel::<Ergebnis>();
        let mut verbindet: Option<tokio::task::JoinHandle<()>> = None;

        loop {
            // Auftraege haben Vorrang: sie kommen von der Oberflaeche und
            // sollen nicht hinter einer langen Abfrage warten.
            tokio::select! {
                biased;

                auftrag = self.auftraege.recv() => {
                    match auftrag {
                        Some(Auftrag::Verbinden { nochmal }) => {
                            // Nicht verbinden, was abgeschaltet ist.
                            //
                            // Die Kontoverwaltung ruft Connect() beim
                            // Hochkommen der Bruecke fuer jedes Konto,
                            // das „automatisch verbindet", und nimmt
                            // dafuer die automatische Anwesenheit statt
                            // der gewuenschten. Am 26.09.2026 standen am
                            // N9 deshalb alle fuenf Konten auf „offline
                            // gewuenscht" und gleichzeitig auf
                            // „verbunden" – abschalten half nur bis zum
                            // naechsten Start der Bruecke. Die
                            // Kontoverwaltung laesst sich nicht aendern
                            // (geschlossen, von aegis gehalten), also
                            // haelt die Bruecke die Entscheidung.
                            //
                            // Im Zweifel wird verbunden: will_offline
                            // meldet nur bei klarem Befund „offline",
                            // und ein zu Unrecht verweigerter Draht
                            // waere schlimmer als ein zu Unrecht
                            // gehaltener.
                            let bus = self.bus.clone();
                            if crate::kontenwache::will_offline(&bus, &protokoll, "Verbinden").await {
                                eprintln!("{protokoll}: offline gewuenscht, verbinde nicht");
                                // Mit dem Grund GEWOLLT, nicht mit 0:
                                // sonst liest die Kontoverwaltung
                                // "unerwartet weg" und ruft sofort
                                // wieder Connect.
                                self.status_melden(STATUS_GETRENNT, GRUND_GEWOLLT).await;
                                if nochmal {
                                    // Andersherum als beim Trennen: setzt
                                    // die Kontoverwaltung die Eigenschaft
                                    // erst nach dem Aufruf, stand oben
                                    // noch „offline" und das Konto blieb
                                    // unten. Ein zweiter Blick holt es.
                                    let wieder = self.senden_an.clone();
                                    tokio::spawn(async move {
                                        tokio::time::sleep(
                                            std::time::Duration::from_secs(3),
                                        )
                                        .await;
                                        let _ = wieder
                                            .send(Auftrag::Verbinden { nochmal: false });
                                    });
                                }
                                continue;
                            }
                            // Ein Griff allein heisst noch nicht, dass
                            // dahinter jemand ist: stirbt der Daemon,
                            // bleibt er liegen. Wer ihn dann ungeprueft
                            // als "verbunden" meldet, sperrt sich selbst
                            // aus -- die Kontenwache sieht ein
                            // verbundenes Konto und stoesst nichts mehr
                            // an, und nur ein Neustart der Bruecke half.
                            if let Some(h) = hintergrund.as_ref() {
                                if !h.lebt().await {
                                    eprintln!("{protokoll}: Griff ist tot -- verbinde neu");
                                    hintergrund = None;
                                }
                            }
                            if hintergrund.is_some() {
                                // Schon verbunden -- den Zustand noch
                                // einmal melden. Mission Control fragt
                                // mehrfach, und wer dann schweigt, gilt
                                // ihm als offline.
                                self.status_melden(STATUS_VERBUNDEN, GRUND_KEINER).await;
                                continue;
                            }
                            // Ein Versuch laeuft schon. Ihn abbrechen und
                            // neu anfangen hiesse, den Daemon ein zweites
                            // Mal zu starten.
                            if verbindet.as_ref().map(|v| !v.is_finished()).unwrap_or(false) {
                                self.status_melden(STATUS_VERBINDET, GRUND_KEINER).await;
                                continue;
                            }
                            // Ohne Netz gar nicht anfangen.
                            //
                            // Sonst startet jeder Versuch die Daemons,
                            // laeuft in deren Fristen und endet im
                            // Fehler -- und weil die Kontoverwaltung das
                            // sofort wiederholt, wird daraus ein
                            // Dauerlauf, der nur Strom kostet. Der Grund
                            // NETZ sagt ihr, dass das Warten an der
                            // Leitung liegt; die Kontenwache holt das
                            // Konto, sobald icd2 wieder etwas meldet.
                            if !crate::netz::netz_da() {
                                eprintln!("{protokoll}: kein Netz -- kein Versuch");
                                self.status_melden(STATUS_GETRENNT, GRUND_NETZ).await;
                                continue;
                            }
                            self.status_melden(STATUS_VERBINDET, GRUND_KEINER).await;
                            let prot = protokoll.clone();
                            let fertig = fertig_an.clone();
                            verbindet = Some(tokio::spawn(async move {
                                let ergebnis = match Hintergrund::oeffnen(&prot).await {
                                    Ok(h) => {
                                        // Der eigene Griff und die
                                        // Chatliste gehoeren noch zum
                                        // Versuch: ohne sie stehen in
                                        // der Nachrichten-App rohe
                                        // Nummern statt Namen.
                                        let eigen = h.eigene_kennung().await;
                                        let namen = h.chats().await;
                                        Ok((h, eigen, namen))
                                    }
                                    Err(e) => Err(e),
                                };
                                let _ = fertig.send(ergebnis);
                            }));
                        }
                        Some(Auftrag::Trennen { nachfassen }) => {
                            // Der Draht bleibt – ausser der Mensch hat es
                            // so gewollt.
                            //
                            // Die Gelegenheitstrennung von Mission
                            // Control und das Abschalten in der
                            // Kontenuebersicht kommen als derselbe
                            // Auftrag an; am Auftrag ist das nicht zu
                            // unterscheiden, an RequestedPresence des
                            // Kontos schon. Siehe
                            // kontenwache::will_offline, dort steht auch,
                            // warum im Zweifel gehalten wird.
                            let bus = self.bus.clone();
                            let gewollt =
                                crate::kontenwache::will_offline(&bus, &protokoll, "Trennen")
                                    .await;
                            self.status_melden(STATUS_GETRENNT, GRUND_GEWOLLT).await;
                            if gewollt {
                                // Auch einen laufenden Versuch: wer
                                // abschaltet, waehrend die Bruecke noch
                                // auf einen Daemon wartet, will nicht,
                                // dass das Konto eine Minute spaeter
                                // doch verbunden ist.
                                if let Some(v) = verbindet.take() {
                                    v.abort();
                                    eprintln!("{protokoll}: Verbindungsversuch abgebrochen");
                                }
                                if hintergrund.is_some() {
                                    eprintln!("{protokoll}: offline gewuenscht, baue den Draht ab");
                                    hintergrund = None;
                                }
                            } else if nachfassen && hintergrund.is_some() {
                                // Noch einmal hinsehen, gleich darauf.
                                //
                                // Dass die Kontoverwaltung die
                                // Eigenschaft setzt, bevor sie trennt,
                                // ist naheliegend, aber nirgends
                                // zugesichert. Kommt sie in der anderen
                                // Reihenfolge, stand oben noch der alte
                                // Wert, und das Abschalten waere wieder
                                // wirkungslos. Ein zweiter Blick kostet
                                // zwei Busfragen und macht die
                                // Entscheidung von der Reihenfolge
                                // unabhaengig. Er laeuft ohne
                                // Nachfassen, damit es dabei bleibt.
                                let wieder = self.senden_an.clone();
                                tokio::spawn(async move {
                                    tokio::time::sleep(
                                        std::time::Duration::from_secs(3),
                                    )
                                    .await;
                                    let _ = wieder
                                        .send(Auftrag::Trennen { nachfassen: false });
                                });
                            }
                        }
                        Some(Auftrag::Senden { griff, an, text }) => {
                            match &hintergrund {
                                Some(h) => match h.senden(&an, &text).await {
                                    Ok(()) => self.gesendet_melden(griff, &text).await,
                                    Err(e) => {
                                        eprintln!("{protokoll}: Senden: {e}");
                                        self.senden_gescheitert(
                                            griff,
                                            &text,
                                            FEHLER_UNBEKANNT,
                                            &e,
                                        )
                                        .await;
                                    }
                                },
                                // Ohne Draht ging die Antwort bisher
                                // lautlos verloren: der Kanal nimmt sie
                                // an, die Schleife wirft sie weg, und in
                                // der Nachrichten-App steht nichts --
                                // kein Eintrag, kein Fehler. Wer am
                                // Geraet einem WhatsApp-Kontakt
                                // antwortete, waehrend das Konto nicht
                                // verbunden war, sah also nur, dass das
                                // Tippen nichts bewirkt.
                                None => {
                                    eprintln!(
                                        "{protokoll}: Senden an {an} nicht moeglich -- kein Draht"
                                    );
                                    self.senden_gescheitert(
                                        griff,
                                        &text,
                                        FEHLER_OFFLINE,
                                        "nicht verbunden",
                                    )
                                    .await;
                                }
                            }
                        }
                        None => return,
                    }
                }

                // Ein Versuch ist durch.
                ergebnis = fertig_von.recv() => {
                    let Some(ergebnis) = ergebnis else { return };
                    match ergebnis {
                        Ok((h, eigen, neue)) => {
                            // Zwischen Anfang und Ende des Versuchs
                            // liegt eine Minute, in der jemand das Konto
                            // abgeschaltet haben kann. Dann gehoert der
                            // frische Draht gleich wieder weg -- sonst
                            // gilt das Konto als verbunden, und die
                            // Kontenwache laesst es oben.
                            if crate::kontenwache::will_offline(&self.bus, &protokoll, "fertig").await {
                                eprintln!("{protokoll}: inzwischen abgeschaltet -- Draht wieder weg");
                                drop(h);
                                self.status_melden(STATUS_GETRENNT, GRUND_GEWOLLT).await;
                            } else {
                                // Erst der eigene Griff, dann alles
                                // andere: ohne ihn gilt die Verbindung
                                // dem Kontoverwalter als nicht
                                // verbunden.
                                {
                                    let mut z = self.z.lock().await;
                                    let name = if eigen.is_empty() {
                                        format!("selbst-{protokoll}")
                                    } else {
                                        eigen.clone()
                                    };
                                    let g = z.kennungen.griff(&name);
                                    z.kennungen.name_setzen(g, &name);
                                    z.selbst = g;
                                    let p = z.protokoll.clone();
                                    z.kennungen.sichern(&p);
                                    eprintln!("{protokoll}: eigener Griff {g} ({name})");
                                }
                                eprintln!("{protokoll}: {} Chats bekannt", neue.len());
                                self.namen_uebernehmen(&neue).await;
                                namen = neue;
                                hintergrund = Some(h);
                                self.status_melden(STATUS_VERBUNDEN, GRUND_KEINER).await;
                            }
                        }
                        Err(e) => {
                            eprintln!("{protokoll}: {e}");
                            // Der Dienst war nicht zu erreichen -- fuer
                            // die Kontoverwaltung dasselbe wie ein
                            // Netzfehler: spaeter wieder, nicht sofort.
                            self.status_melden(STATUS_GETRENNT, GRUND_NETZ).await;
                        }
                    }
                }

                chat = self.gelesen.recv() => {
                    let Some(chat) = chat else { return };
                    if let Some(m) = self.melder.as_mut() {
                        m.schliessen(&chat).await;
                    }
                }

                wunsch = self.kanal_wuensche.recv() => {
                    let Some((griff, melden)) = wunsch else { return };
                    self.kanal_sichern(griff).await;
                    if melden {
                        self.an_commhistory(griff, false).await;
                    }
                }

                nachrichten = async {
                    match hintergrund.as_mut() {
                        Some(h) => h.naechste(&namen).await,
                        None => {
                            // Ohne Hintergrund nicht heisslaufen.
                            tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                            Vec::new()
                        }
                    }
                } => {
                    for n in nachrichten {
                        self.zustellen(n, &mut namen).await;
                    }
                }
            }
        }
    }

    /// Den Zustand melden – mit Grund.
    ///
    /// Der Grund ist kein Beiwerk: er entscheidet, ob die
    /// Kontoverwaltung es gleich wieder versucht. Siehe die
    /// GRUND_-Konstanten in main.rs.
    async fn status_melden(&self, status: u32, grund: u32) {
        {
            let mut z = self.z.lock().await;
            if z.status == status {
                // Trotzdem melden: siehe oben.
            }
            z.status = status;
        }
        let pfad = self.z.lock().await.pfad.clone();
        if let Ok(emitter) = SignalEmitter::new(&self.bus, pfad) {
            let _ = Verbindung::tp_status_changed(&emitter, status, grund).await;
        }
        eprintln!("Zustand: {status} (Grund {grund})");
    }

    async fn namen_uebernehmen(&self, namen: &HashMap<String, String>) {
        let (pfad, geaendert) = {
            let mut z = self.z.lock().await;
            let mut geaendert: Vec<(u32, String)> = Vec::new();
            for (kennung, name) in namen {
                let g = z.kennungen.griff(kennung);
                if z.kennungen.name(g) != *name {
                    geaendert.push((g, name.clone()));
                }
                z.kennungen.name_setzen(g, name);
                z.chats.insert(kennung.clone(), name.clone());
            }
            let p = z.protokoll.clone();
            z.kennungen.sichern(&p);
            (z.pfad.clone(), geaendert)
        };

        // Seit InspectHandles die Kennung liefert, ist dies der Weg, auf
        // dem die Nachrichten-App den Namen erfaehrt.
        if geaendert.is_empty() {
            return;
        }
        if let Ok(pfad) = zbus::zvariant::ObjectPath::try_from(pfad) {
            if let Ok(emitter) = SignalEmitter::new(&self.bus, pfad) {
                let _ = crate::verbindung::Namen::aliases_changed(&emitter, geaendert).await;
            }
        }
    }

    /// Legt einen Kanal an, falls er fehlt, und meldet ihn.
    async fn kanal_sichern(&mut self, griff: u32) -> String {
        if let Some(pfad) = self.z.lock().await.kanaele.get(&griff) {
            return pfad.clone();
        }
        let (pfad, kennung) = {
            let mut z = self.z.lock().await;
            let pfad = match z.vorgemerkt.remove(&griff) {
                // Jemand hat den Pfad schon bekommen; ein zweiter waere
                // eine Adresse, unter der nie etwas erscheint.
                Some(p) => p,
                None => {
                    z.naechster_kanal += 1;
                    format!("{}/TextChannel{}", z.pfad, z.naechster_kanal)
                }
            };
            z.kanaele.insert(griff, pfad.clone());
            // Die KENNUNG, nicht der Anzeigename: Text.Send nimmt genau
            // dieses Feld als Empfaengeradresse, und ein Name ist keine.
            let kennung = z
                .kennungen
                .kennung(griff)
                .map(|s| s.to_string())
                .unwrap_or_else(|| z.kennungen.name(griff));
            (pfad, kennung)
        };

        let kz = Arc::new(Mutex::new(KanalZustand {
            pfad: pfad.clone(),
            griff,
            griffart: GRIFF_KONTAKT,
            kennung,
            schild: String::new(),
            ausstehend: Vec::new(),
            naechste_nummer: 0,
            geschlossen: false,
            zuletzt_gemeldet: std::time::Instant::now()
                - std::time::Duration::from_secs(3600),
        }));
        self.kanalzustaende.insert(griff, kz.clone());

        // Der Kontopfad wird einmal erfragt und behalten: der
        // Kontoverwalter antwortet nicht immer schnell, und jeder Kanal
        // braucht denselben.
        let kontopfad = {
            let vorhanden = self.z.lock().await.kontopfad.clone();
            if vorhanden.is_empty() {
                let p = self.kontopfad().await;
                self.z.lock().await.kontopfad = p.clone();
                p
            } else {
                vorhanden
            }
        };
        // Die Nachrichten-App kennt den Chat unter seinem Schild, nicht
        // unter der Kennung -- startConversation will genau das.
        let schild = self.z.lock().await.kennungen.schild(griff);
        kz.lock().await.schild = schild.clone();

        let server = self.bus.object_server();
        let _ = server.at(pfad.clone(), Kanal { z: kz.clone() }).await;
        let _ = server
            .at(
                pfad.clone(),
                Text {
                    z: kz.clone(),
                    senden: self.senden_kanal(),
                    gelesen: self.gelesen_an.clone(),
                },
            )
            .await;
        let _ = server
            .at(
                pfad.clone(),
                crate::kanal::Oeffner {
                    bus: self.bus.clone(),
                    kontopfad,
                    schild,
                },
            )
            .await;

        // NewChannel und NewChannels: Mission Control hoert auf beides,
        // je nach Alter der Schnittstelle.
        let (eigenschaften, verbindungspfad) = {
            let z = self.z.lock().await;
            (crate::kanal_eigenschaften(&z, griff, &pfad), z.pfad.clone())
        };
        if let Ok(emitter) = SignalEmitter::new(&self.bus, verbindungspfad) {
            if let Ok(p) = zbus::zvariant::ObjectPath::try_from(pfad.clone()) {
                let _ = Verbindung::new_channel(
                    &emitter,
                    p.clone(),
                    crate::IF_TEXT,
                    GRIFF_KONTAKT,
                    griff,
                    false,
                )
                .await;
                let _ = Anfragen::new_channels(&emitter, vec![(p, eigenschaften)]).await;
            }
        }
        eprintln!("Kanal angelegt: {pfad}");
        pfad
    }

    /// Ein Sender, der Sendewuensche aus einem Kanal in die Schleife traegt.
    fn senden_kanal(&self) -> mpsc::UnboundedSender<(u32, String, String)> {
        let an = self.senden_an.clone();
        let (s, mut r) = mpsc::unbounded_channel::<(u32, String, String)>();
        tokio::spawn(async move {
            while let Some((griff, ziel, text)) = r.recv().await {
                let _ = an.send(Auftrag::Senden { griff, an: ziel, text });
            }
        });
        s
    }

    /// Meldet die eigene Nachricht auf ihrem Kanal.
    ///
    /// Ohne dieses Signal verschwindet sie beim Absenden: die
    /// Nachrichten-App zeigt nur, was ihr der Kanal meldet, und fuer
    /// Eingehendes tat er das immer, fuer Eigenes nie. Erst Sent macht
    /// aus dem Absenden einen Eintrag im Gespraechsfaden.
    async fn gesendet_melden(&self, griff: u32, text: &str) {
        let Some(pfad) = self.z.lock().await.kanaele.get(&griff).cloned() else {
            return;
        };
        let zeit = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0) as u32;
        if let Ok(emitter) = SignalEmitter::new(&self.bus, pfad) {
            let _ = Text::sent(&emitter, zeit, 0, text).await;
        }
    }

    /// Sagt es, wenn eine Antwort nicht hinausgegangen ist.
    ///
    /// Zweimal, denn eines allein genuegt hier nicht: `SendError` ist der
    /// Weg, den Telepathy vorsieht, und die Nachrichten-App bekommt ihn
    /// auf demselben Kanal, auf dem sie `Send` gerufen hat. Weil auf
    /// Harmattan aber commhistory-daemon keinen Kanal annimmt (siehe
    /// meldung.rs), kann es sein, dass niemand das Signal auswertet --
    /// darum zusaetzlich ein Banner, derselbe Weg wie bei einer neuen
    /// Nachricht.
    async fn senden_gescheitert(&mut self, griff: u32, text: &str, fehler: u32, grund: &str) {
        let Some(pfad) = self.z.lock().await.kanaele.get(&griff).cloned() else {
            return;
        };
        let zeit = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0) as u32;
        if let Ok(emitter) = SignalEmitter::new(&self.bus, pfad.clone()) {
            let _ = Text::send_error(&emitter, fehler, zeit, 0, text).await;
        }
        let (kennung, schild) = match self.kanalzustaende.get(&griff) {
            Some(kz) => {
                let k = kz.lock().await;
                (k.kennung.clone(), k.schild.clone())
            }
            None => return,
        };
        if let Some(m) = self.melder.as_mut() {
            let kurz: String = text.chars().take(60).collect();
            m.melden(
                &kennung,
                &schild,
                "",
                &format!("Nicht gesendet ({grund}): {kurz}"),
                &pfad,
            )
            .await;
        }
    }

    async fn zustellen(&mut self, n: crate::hintergrund::NeueNachricht, namen: &mut HashMap<String, String>) {
        if !n.chat_name.is_empty() {
            namen.insert(n.chat.clone(), n.chat_name.clone());
        }
        let griff = {
            let mut z = self.z.lock().await;
            let g = z.kennungen.griff(&n.chat);
            if !n.chat_name.is_empty() {
                z.kennungen.name_setzen(g, &n.chat_name);
            }
            let p = z.protokoll.clone();
            z.kennungen.sichern(&p);
            g
        };
        let pfad = self.kanal_sichern(griff).await;

        // In einer Gruppe den Absender voranstellen -- die
        // Nachrichten-App zeigt sonst nur den Gruppennamen, und man weiss
        // nicht, wer spricht.
        let roh = n.text.clone();
        let text = if n.absender.is_empty() {
            n.text
        } else {
            format!("<{}> {}", n.absender, n.text)
        };

        let (nummer, offen) = {
            let Some(kz) = self.kanalzustaende.get(&griff) else { return };
            let mut k = kz.lock().await;
            k.naechste_nummer += 1;
            let nummer = k.naechste_nummer;
            let offen = k.ausstehend.len();
            k.ausstehend.push((
                nummer,
                n.zeit as u32,
                griff,
                0,
                0,
                text.clone(),
            ));
            (nummer, offen)
        };

        if let Ok(emitter) = SignalEmitter::new(&self.bus, pfad.clone()) {
            let _ =
                Text::received(&emitter, nummer, n.zeit as u32, griff, 0, 0, &text).await;
        }

        // Und sichtbar melden. Das taete sonst commhistory-daemon, der
        // aber keinen Kanal annimmt -- siehe meldung.rs.
        if let Some(m) = self.melder.as_mut() {
            let name = namen.get(&n.chat).cloned().unwrap_or_default();
            m.melden(&n.chat, &name, &n.absender, &roh, &pfad).await;
        }

        // An CommHistory melden, wenn es noetig ist.
        //
        // Noetig ist es, wenn schon etwas Unbestaetigtes im Kanal lag --
        // dann hoert offenbar niemand mehr zu. Die Nachrichten-App
        // schliesst einen Kanal, sobald man die Unterhaltung verlaesst,
        // und ab da stapeln sich die Nachrichten unsichtbar. Genau das
        // war bei pybridge zu sehen.
        let lange_her = {
            let Some(kz) = self.kanalzustaende.get(&griff) else { return };
            let k = kz.lock().await;
            k.zuletzt_gemeldet.elapsed() > std::time::Duration::from_secs(60)
        };
        if offen > 0 || lange_her {
            if let Some(kz) = self.kanalzustaende.get(&griff) {
                kz.lock().await.zuletzt_gemeldet = std::time::Instant::now();
            }
            self.an_commhistory(griff, true).await;
        }
    }

    /// Meldet einen Kanal an CommHistory und, wenn gewuenscht, an die
    /// Nachrichten-App.
    ///
    /// pybridge startet dafuer einen eigenen Python-Prozess. Hier sind es
    /// zwei D-Bus-Aufrufe im selben Prozess – das war der Grund, warum
    /// beim Nachholen vieler Nachrichten die Last auf ueber sieben stieg.
    async fn an_commhistory(&self, griff: u32, nur_beobachten: bool) {
        let (pfad, eigenschaften, verbindungspfad) = {
            let z = self.z.lock().await;
            let Some(pfad) = z.kanaele.get(&griff).cloned() else { return };
            let e = crate::kanal_eigenschaften(&z, griff, &pfad);
            (pfad, e, z.pfad.clone())
        };
        let Ok(kanalpfad) = zbus::zvariant::ObjectPath::try_from(pfad) else { return };
        let Ok(connpfad) = zbus::zvariant::ObjectPath::try_from(verbindungspfad) else {
            return;
        };
        let konto = self.kontopfad().await;
        let Ok(kontopfad) = zbus::zvariant::ObjectPath::try_from(konto) else { return };

        let bus = self.bus.clone();
        let kanalpfad = kanalpfad.to_owned();
        let connpfad = connpfad.to_owned();
        let kontopfad = kontopfad.to_owned();

        // Nebenlaeufig und mit Frist.
        //
        // CommHistory antwortet auf diesem Geraet nicht einmal auf
        // Introspect, und zbus wartet ohne Zeitgrenze -- ein Aufruf in
        // der Schleife legte sie damit still. pybridge startet dafuer
        // einen Wegwerfprozess; hier genuegt eine eigene Aufgabe.
        //
        // Die Antwort interessiert ohnehin nicht: entweder CommHistory
        // nimmt den Kanal an oder nicht, ruecknehmen liesse sich nichts.
        tokio::spawn(async move {
            // Die Pfade muessen die Aufrufe ueberleben -- als
            // Zwischenwerte im Argument waeren sie vorher fort.
            let kp = kanalpfad.as_ref();
            let cp = connpfad.as_ref();
            let kop = kontopfad.as_ref();
            let kanaele = vec![(kp, eigenschaften)];
            let leer: HashMap<String, zbus::zvariant::OwnedValue> = HashMap::new();
            let keine: Vec<zbus::zvariant::ObjectPath> = Vec::new();
            let wurzel = zbus::zvariant::ObjectPath::try_from("/").unwrap();

            let args_beobachten = (&kop, &cp, &kanaele, &wurzel, &keine, &leer);
            let beobachten = bus.call_method(
                Some("org.freedesktop.Telepathy.Client.CommHistory"),
                "/org/freedesktop/Telepathy/Client/CommHistory",
                Some("org.freedesktop.Telepathy.Client.Observer"),
                "ObserveChannels",
                &args_beobachten,
            );
            match tokio::time::timeout(std::time::Duration::from_secs(20), beobachten)
                .await
            {
                Ok(Ok(_)) => eprintln!("CommHistory hat Griff {griff} angenommen"),
                Ok(Err(e)) => eprintln!("CommHistory: {e}"),
                Err(_) => eprintln!("CommHistory antwortet nicht (Griff {griff})"),
            }

            if nur_beobachten {
                return;
            }

            let args_zeigen = (&kop, &cp, &kanaele, &keine, 0u64, &leer);
            let zeigen = bus.call_method(
                Some("org.freedesktop.Telepathy.Client.Messaging"),
                "/org/freedesktop/Telepathy/Client/Messaging",
                Some("org.freedesktop.Telepathy.Client.Handler"),
                "HandleChannels",
                &args_zeigen,
            );
            match tokio::time::timeout(std::time::Duration::from_secs(20), zeigen).await {
                Ok(Ok(_)) => eprintln!("Nachrichten-App hat Griff {griff} angenommen"),
                Ok(Err(e)) => eprintln!("Nachrichten-App: {e}"),
                Err(_) => eprintln!("Nachrichten-App antwortet nicht (Griff {griff})"),
            }
        });
    }

    /// Der Pfad unseres Kontos beim Kontoverwalter.
    ///
    /// Er muss stimmen, sonst schreibt CommHistory den Verlauf unter ein
    /// fremdes Konto. Deshalb gefragt statt geraten.
    async fn kontopfad(&self) -> String {
        let protokoll = self.z.lock().await.protokoll.clone();
        let suche = format!("/{}/{protokoll}/", crate::CM_NAME);
        if let Ok(antwort) = self
            .bus
            .call_method(
                Some("org.freedesktop.Telepathy.AccountManager"),
                "/org/freedesktop/Telepathy/AccountManager",
                Some("org.freedesktop.DBus.Properties"),
                "Get",
                &(
                    "org.freedesktop.Telepathy.AccountManager",
                    "ValidAccounts",
                ),
            )
            .await
        {
            if let Ok(v) = antwort.body().deserialize::<zbus::zvariant::Value>() {
                if let zbus::zvariant::Value::Array(a) = v {
                    for e in a.iter() {
                        if let zbus::zvariant::Value::ObjectPath(p) = e {
                            let s = p.as_str().to_string();
                            if s.contains(&suche) {
                                return s;
                            }
                        }
                    }
                }
            }
        }
        format!(
            "/org/freedesktop/Telepathy/Account/{}/{protokoll}/{protokoll}0",
            crate::CM_NAME
        )
    }
}

pub const _K: u32 = IF_KANAL.len() as u32;
