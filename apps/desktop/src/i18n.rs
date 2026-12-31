//! UI languages. English is both the lookup key and the fallback. `mon why` and copied reports
//! always use English.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use mon_collect::data_dir;

static GERMAN: AtomicBool = AtomicBool::new(false);

const GERMAN_TEXTS: &[(&str, &str)] = &[
    ("Computers", "Rechner"),
    ("All computers", "Alle Rechner"),
    ("Manage computers", "Rechner verwalten"),
    (
        "Latest received values per computer",
        "Zuletzt empfangene Werte je Rechner",
    ),
    (
        "Latest received values. Choose a computer to open its dashboard.",
        "Zuletzt empfangene Werte. Einen Rechner wählen, um sein Dashboard zu öffnen.",
    ),
    ("Receiving data", "Datenempfang aktiv"),
    ("Waiting for data", "Warte auf Daten"),
    ("Stale data", "Veraltete Daten"),
    ("Offline", "Offline"),
    (
        "No data received in this session",
        "In dieser Sitzung noch keine Daten empfangen",
    ),
    ("Memory unavailable", "Speicherwert nicht verfügbar"),
    ("Received {} ago", "Vor {} empfangen"),
    (
        "Source timestamp: {}. Displayed in this PC's time zone; the source clock may differ. Freshness uses reception time.",
        "Zeitstempel der Quelle: {}. Anzeige in der Zeitzone dieses PCs; die Uhr der Quelle kann abweichen. Das Datenalter zählt ab Empfang.",
    ),
    ("No findings", "Keine Befunde"),
    ("No current assessment", "Keine aktuelle Bewertung"),
    ("Open dashboard →", "Dashboard öffnen →"),
    ("Connection settings →", "Verbindungseinstellungen →"),
    ("Open computer {}", "Rechner {} öffnen"),
    ("Appearance", "Darstellung"),
    ("Dark", "Dunkel"),
    ("Light", "Hell"),
    ("System", "System"),
    (
        "Changes apply immediately. System follows the light or dark appearance of the operating system.",
        "Änderungen gelten sofort. „System“ übernimmt die helle oder dunkle Darstellung des Betriebssystems.",
    ),
    (
        "Could not save appearance. The selection applies to this session.",
        "Darstellung konnte nicht gespeichert werden. Die Auswahl gilt für diese Sitzung.",
    ),
    ("Columns", "Spalten"),
    ("Choose columns", "Spalten auswählen"),
    ("Reset columns", "Standardspalten wiederherstellen"),
    (
        "Applies to all process tables.",
        "Gilt für alle Prozesstabellen.",
    ),
    (
        "Could not save column selection.",
        "Spaltenauswahl konnte nicht gespeichert werden.",
    ),
    ("Process name", "Prozessname"),
    ("Description", "Beschreibung"),
    ("Publisher (file)", "Herausgeber (Datei)"),
    (
        "Executable file metadata, not a verified signature. For groups, this describes the representative process. Unavailable values are shown as a dash; recordings do not contain this metadata.",
        "Angaben aus der EXE-Datei, keine geprüfte Signatur. Bei Gruppen gehören sie zum repräsentativen Prozess. Nicht verfügbare Angaben erscheinen als Strich; Aufzeichnungen enthalten diese Metadaten nicht.",
    ),
    ("Type", "Typ"),
    ("CPU history", "CPU-Verlauf"),
    ("Application", "Anwendung"),
    ("Agent", "Agent"),
    ("Process", "Prozess"),
    ("Without agent", "Ohne Agent"),
    (
        "For groups, PID and process name identify the representative process.",
        "Bei Gruppen gehören PID und Prozessname zum repräsentativen Prozess.",
    ),
    ("Parent folder", "Übergeordneter Ordner"),
    ("Parent folders", "Übergeordnete Ordner"),
    // Settings
    ("Settings", "Einstellungen"),
    (
        "Capture, permissions and preferences",
        "Erfassung, Rechte und persönliche Einstellungen",
    ),
    (
        "Sample data: system changes are disabled.",
        "Beispieldaten: Änderungen am System sind deaktiviert.",
    ),
    ("Capture permissions", "Erfassungsrechte"),
    ("Full capture active", "Vollständige Erfassung aktiv"),
    (
        "Kernel events unavailable",
        "Kernel-Ereignisse nicht verfügbar",
    ),
    ("Basic capture", "Basiserfassung"),
    (
        "Waiting for capture status",
        "Erfassungsstatus wird geladen",
    ),
    (
        "Basic capture works without administrator rights. Full capture adds kernel events for processes that live less than a second and the network traffic of each process.",
        "Die Basiserfassung funktioniert ohne Adminrechte. Die vollständige Erfassung ergänzt Kernel-Ereignisse für Prozesse, die kürzer als eine Sekunde leben, und den Netzwerkverkehr jedes Prozesses.",
    ),
    ("Restart as administrator", "Als Administrator neu starten"),
    ("Lumon is already running", "Lumon läuft bereits"),
    (
        "This start is newer than the running Lumon.",
        "Dieser Start ist neuer als das laufende Lumon.",
    ),
    (
        "This start is older than the running Lumon.",
        "Dieser Start ist älter als das laufende Lumon.",
    ),
    (
        "This start differs from the running Lumon.",
        "Dieser Start unterscheidet sich vom laufenden Lumon.",
    ),
    (
        "Switching closes the running Lumon as its close button would and opens this build.",
        "Wechseln schließt das laufende Lumon wie sein Schließen-Knopf und öffnet diesen Build.",
    ),
    ("Running Lumon", "Laufendes Lumon"),
    ("This start", "Dieser Start"),
    ("Keep running Lumon", "Laufendes Lumon behalten"),
    ("Switch to this build", "Zu diesem Build wechseln"),
    ("Try again", "Erneut versuchen"),
    (
        "Closing the running Lumon…",
        "Laufendes Lumon wird geschlossen …",
    ),
    ("Not reported", "Nicht gemeldet"),
    ("File date", "Dateidatum"),
    ("Process no longer running", "Prozess läuft nicht mehr"),
    (
        "The running Lumon did not close. Close it yourself or try again.",
        "Das laufende Lumon hat sich nicht geschlossen. Bitte selbst schließen oder erneut versuchen.",
    ),
    (
        "Could not start this build: {}",
        "Dieser Build ließ sich nicht starten: {}",
    ),
    (
        "The running Lumon has no window to close",
        "Das laufende Lumon hat kein Fenster, das sich schließen ließe",
    ),
    (
        "The running Lumon has administrator rights and cannot be closed from here",
        "Das laufende Lumon hat Administratorrechte und lässt sich von hier aus nicht schließen",
    ),
    (
        "Windows asks for confirmation. This restarts the app; sensor access is configured separately below.",
        "Windows fragt nach einer Bestätigung. Die App startet dabei neu; der Sensorzugriff wird unten separat eingerichtet.",
    ),
    ("Background recording", "Hintergrundaufzeichnung"),
    (
        "Records even when this window is closed, so you can review earlier hangs.",
        "Zeichnet auch bei geschlossenem Fenster auf, damit sich frühere Hänger untersuchen lassen.",
    ),
    ("Language", "Sprache"),
    (
        "Changes apply immediately. Copied reports remain in English.",
        "Änderungen wirken sofort. Kopierte Berichte bleiben auf Englisch.",
    ),
    ("Sensor update available", "Sensoraktualisierung verfügbar"),
    ("Sensor readings active", "Sensormesswerte verfügbar"),
    (
        "Installed, no current readings",
        "Eingerichtet, keine aktuellen Messwerte",
    ),
    ("Not configured", "Nicht eingerichtet"),
    (
        "CPU temperature and motherboard fans use a separate background component. Setup needs administrator confirmation once; the app itself can stay in basic capture.",
        "CPU-Temperatur und Mainboard-Lüfter nutzen eine eigene Hintergrundkomponente. Die Einrichtung braucht einmalig eine Adminbestätigung; die App kann weiter mit Basiserfassung laufen.",
    ),
    (
        "Sensor access starts at sign-in and runs without a console window.",
        "Der Sensorzugriff startet bei der Anmeldung und läuft ohne Konsolenfenster.",
    ),
    (
        "Waiting for sensor setup to finish…",
        "Sensoreinrichtung wird abgeschlossen …",
    ),
    ("Set up sensor access", "Sensorzugriff einrichten"),
    (
        "Setup, updates and removal require Windows administrator confirmation. Removal stops the sensor component and removes its sign-in task.",
        "Einrichtung, Aktualisierung und Entfernung brauchen eine Windows-Adminbestätigung. Die Entfernung beendet die Sensorkomponente und entfernt ihren automatischen Start.",
    ),
    // Pages
    ("Overview", "Übersicht"),
    ("Processes", "Prozesse"),
    ("Memory", "Speicher"),
    ("Disks", "Laufwerke"),
    ("Network", "Netzwerk"),
    ("Storage", "Speicherplatz"),
    ("Autostarts", "Autostart"),
    ("Start automatically", "Starten automatisch"),
    ("Locked", "Gesperrt"),
    ("Won't start", "Startet nicht"),
    (
        "Its program was not found",
        "Sein Programm wurde nicht gefunden",
    ),
    (
        "Its program is not installed (TryExec)",
        "Sein Programm ist nicht installiert (TryExec)",
    ),
    (
        "Starts only in other desktop environments (OnlyShowIn)",
        "Startet nur in anderen Arbeitsumgebungen (OnlyShowIn)",
    ),
    (
        "Does not start in this desktop environment (NotShowIn)",
        "Startet nicht in dieser Arbeitsumgebung (NotShowIn)",
    ),
    (
        "could not create a temporary file",
        "Zwischendatei ließ sich nicht anlegen",
    ),
    ("Switched off", "Ausgeschaltet"),
    ("{} entries", "{} Einträge"),
    (
        "Changes take effect at the next sign-in",
        "Änderungen gelten ab der nächsten Anmeldung",
    ),
    (
        "Name, publisher or command",
        "Name, Herausgeber oder Befehl",
    ),
    ("On", "An"),
    ("Publisher", "Herausgeber"),
    ("Source", "Quelle"),
    ("Applies to", "Gilt für"),
    ("Status", "Status"),
    (
        "No entry matches the filter.",
        "Kein Eintrag passt zum Filter.",
    ),
    ("Startup folder", "Autostart-Ordner"),
    ("Scheduled task", "Geplante Aufgabe"),
    ("Autostart entry", "Autostart-Eintrag"),
    ("Session service", "Sitzungsdienst"),
    ("Switch off {}", "{} ausschalten"),
    ("Switch on {}", "{} einschalten"),
    (
        "Select an entry to see its command and where it is defined.",
        "Einen Eintrag wählen, um seinen Befehl und seinen Fundort zu sehen.",
    ),
    ("Starts automatically", "Startet automatisch"),
    ("Switch off", "Ausschalten"),
    ("Switch on", "Einschalten"),
    ("Command", "Befehl"),
    ("Show in folder", "Im Ordner zeigen"),
    ("Defined in", "Eingetragen in"),
    (
        "Autostarts are shown for this computer only.",
        "Autostarts werden nur für diesen Rechner angezeigt.",
    ),
    ("Reading autostarts…", "Autostarts werden gelesen …"),
    (
        "Autostarts could not be read",
        "Autostarts ließen sich nicht lesen",
    ),
    (
        "Autostarts could not be read: {}",
        "Autostarts ließen sich nicht lesen: {}",
    ),
    ("Running now", "Läuft gerade"),
    ("All users", "Alle Benutzer"),
    ("This user", "Dieser Benutzer"),
    ("No autostarts found.", "Keine Autostarts gefunden."),
    ("Registry", "Registry"),
    (
        "Run keys of this user and of all users, as in Task Manager.",
        "Run-Schlüssel dieses Benutzers und aller Benutzer, wie im Task-Manager.",
    ),
    ("Run once", "Einmal starten"),
    (
        "Start once at the next sign-in, then remove themselves.",
        "Starten einmal bei der nächsten Anmeldung und entfernen sich dann.",
    ),
    ("Startup folders", "Autostart-Ordner"),
    (
        "Shortcuts in the startup folders.",
        "Verknüpfungen in den Autostart-Ordnern.",
    ),
    ("Scheduled tasks", "Geplante Aufgaben"),
    (
        "Tasks that start at sign-in or system start. Tasks of Windows itself are left out.",
        "Aufgaben, die bei der Anmeldung oder beim Systemstart starten. Aufgaben von Windows selbst fehlen.",
    ),
    ("Autostart entries", "Autostart-Einträge"),
    (
        "Desktop entries in the autostart folders.",
        "Desktop-Einträge in den Autostart-Ordnern.",
    ),
    ("Session services", "Sitzungsdienste"),
    (
        "systemd user services that start with the session.",
        "systemd-Benutzerdienste, die mit der Sitzung starten.",
    ),
    (
        "Switched on: {}. Takes effect at the next sign-in.",
        "Eingeschaltet: {}. Gilt ab der nächsten Anmeldung.",
    ),
    (
        "Switched off: {}. Takes effect at the next sign-in.",
        "Ausgeschaltet: {}. Gilt ab der nächsten Anmeldung.",
    ),
    ("Needs administrator rights", "Braucht Administratorrechte"),
    (
        "Runs once at the next sign-in; Windows has no switch for it",
        "Startet einmal bei der nächsten Anmeldung; Windows hat dafür keinen Schalter",
    ),
    (
        "Enabled for all users; needs administrator rights",
        "Für alle Benutzer aktiviert; braucht Administratorrechte",
    ),
    (
        "Task Scheduler is not available",
        "Die Aufgabenplanung ist nicht verfügbar",
    ),
    ("unknown entry", "Unbekannter Eintrag"),
    ("no home directory", "Kein Benutzerverzeichnis"),
    ("History", "Verlauf"),
    ("Performance", "Leistung"),
    ("Selected time", "Gewählter Zeitpunkt"),
    ("Devices & sensors", "Geräte & Sensoren"),
    ("Sensors", "Sensoren"),
    (
        "Processor details unavailable",
        "Prozessordetails nicht verfügbar",
    ),
    ("Physical memory", "Arbeitsspeicher"),
    ("Capacity unavailable", "Kapazität nicht verfügbar"),
    ("{} total", "{} gesamt"),
    ("All drives", "Alle Laufwerke"),
    (
        "Activity of the selected drive",
        "Aktivität des gewählten Laufwerks",
    ),
    (
        "Drive details unavailable",
        "Laufwerksdetails nicht verfügbar",
    ),
    ("Drives: {}", "Laufwerke: {}"),
    ("Sample graphics card", "Beispielgrafikkarte"),
    ("Graphics card", "Grafikkarte"),
    ("Integrated graphics", "Integrierte Grafik"),
    ("Shared memory", "Gemeinsamer Speicher"),
    (
        "Process values cover all graphics adapters",
        "Prozesswerte gelten für alle Grafikadapter",
    ),
    (
        "Dedicated memory capacity unavailable",
        "Kapazität des Grafikspeichers nicht verfügbar",
    ),
    ("{} dedicated memory", "{} Grafikspeicher"),
    ("All network interfaces", "Alle Netzwerkschnittstellen"),
    (
        "Combined traffic on this computer",
        "Gesamter Datenverkehr dieses Rechners",
    ),
    ("Sample processor", "Beispielprozessor"),
    ("Logical processors", "Logische Prozessoren"),
    ("{} logical processors", "{} logische Prozessoren"),
    ("Logical processor {}: {}", "Logischer Prozessor {}: {}"),
    (
        "No processor data available",
        "Keine Prozessordaten verfügbar",
    ),
    ("Total utilization", "Gesamtauslastung"),
    ("Drive {}", "Laufwerk {}"),
    ("All adapters · {}", "Alle Adapter · {}"),
    (
        "Temperature · fan · power",
        "Temperatur · Lüfter · Leistung",
    ),
    ("Sensor unavailable", "Sensor nicht verfügbar"),
    (
        "Available sensors · missing readings leave gaps",
        "Verfügbare Sensoren · fehlende Messwerte bleiben Lücken",
    ),
    ("GPU temperature", "GPU-Temperatur"),
    (
        "Thermal zone is not a CPU package temperature. CPU and motherboard sensors require the optional sensor provider.",
        "Die thermische Zone ist keine CPU-Pakettemperatur. CPU- und Mainboard-Sensoren benötigen die optionale Sensorquelle.",
    ),
    ("Activity", "Aktivität"),
    ("Recordings", "Aufzeichnungen"),
    ("Storage location", "Speicherort"),
    ("Refresh", "Aktualisieren"),
    ("No recordings yet", "Noch keine Aufzeichnungen"),
    ("Loading recordings…", "Aufzeichnungen werden geladen…"),
    (
        "Cannot read recordings: {}",
        "Aufzeichnungen können nicht gelesen werden: {}",
    ),
    (
        "Recording scan interrupted",
        "Abfrage der Aufzeichnungen unterbrochen",
    ),
    ("{} files · {} on disk", "{} Dateien · {} auf Datenträger"),
    ("{} bytes", "{} Bytes"),
    // Command palette
    ("Search", "Suchen"),
    ("Page, program or action", "Seite, Programm oder Aktion"),
    ("Nothing found", "Nichts gefunden"),
    ("Page", "Seite"),
    ("Action", "Aktion"),
    ("Program", "Programm"),
    ("Pause", "Anhalten"),
    ("Back to now", "Zurück zum Jetzt"),
    // Sidebar and footer
    ("Sample data", "Beispieldaten"),
    ("Record at sign-in", "Beim Start aufzeichnen"),
    (
        "Keeps a low-overhead background recorder running, so past hangs can be explained even when this window was closed.\n{} opens this window.",
        "Lässt eine sparsame Aufzeichnung im Hintergrund laufen. So lassen sich Hänger auch dann erklären, wenn dieses Fenster geschlossen war.\n{} öffnet dieses Fenster.",
    ),
    (
        "collectord.exe not found next to this program",
        "collectord.exe liegt nicht neben diesem Programm",
    ),
    ("Background recording on", "Aufzeichnung im Hintergrund an"),
    ("Full capture", "Volle Erfassung"),
    ("Sensor access", "Sensorzugriff"),
    ("Sensor access…", "Sensorzugriff …"),
    ("Sensor access silent", "Sensorzugriff stumm"),
    ("Set up again", "Neu einrichten"),
    ("Update sensor access", "Sensorzugriff aktualisieren"),
    (
        "A newer sensor component is available. Needs administrator confirmation once.",
        "Eine neuere Sensor-Komponente liegt bereit. Braucht einmal die Bestätigung als Administrator.",
    ),
    ("Remove sensor access", "Sensorzugriff entfernen"),
    ("Sensor access set up", "Sensorzugriff eingerichtet"),
    ("Sensor access removed", "Sensorzugriff entfernt"),
    (
        "Set up CPU temperature and fan sensors. Needs administrator confirmation once.",
        "CPU-Temperatur und Lüfter einrichten. Braucht einmal die Bestätigung als Administrator.",
    ),
    (
        "CPU and mainboard sensors active. Right-click to remove access.",
        "CPU- und Mainboard-Sensoren aktiv. Rechtsklick entfernt den Zugriff.",
    ),
    (
        "Sensor access is set up but sends no values. Right-click to set it up again or remove it.",
        "Der Sensorzugriff ist eingerichtet, liefert aber keine Werte. Rechtsklick richtet ihn neu ein oder entfernt ihn.",
    ),
    (
        "CPU temperature and fans need sensor access: Settings → Sensor access.",
        "CPU-Temperatur und Lüfter brauchen den Sensorzugriff: Einstellungen → Sensorzugriff.",
    ),
    ("CCDs", "CCDs"),
    ("Package power", "Package-Leistung"),
    ("Cooling", "Kühlung"),
    ("Mainboard", "Mainboard"),
    ("CPU temperature", "CPU-Temperatur"),
    ("CPU power", "CPU-Leistung"),
    ("Mainboard temperature", "Mainboard-Temperatur"),
    ("Kernel events off", "Kernel-Events aus"),
    (
        "Kernel events active: short-lived processes are captured.",
        "Kernel-Events aktiv: Auch kurzlebige Prozesse werden erfasst.",
    ),
    (
        "Restart as administrator to capture processes that live under 1 s.",
        "Als Administrator neu starten, um Prozesse unter 1 s zu erfassen.",
    ),
    ("Self {} % of a core", "Selbst {} % eines Kerns"),
    ("{} history", "{} Verlauf"),
    ("Recording: {}", "Aufzeichnung: {}"),
    ("Enlarge chart", "Diagramm vergrößern"),
    ("Snapshot", "Momentaufnahme"),
    (
        "Click to pin a sample · Left / Right to step through samples",
        "Klick fixiert einen Messpunkt · Links / Rechts wechselt den Messpunkt",
    ),
    ("CPU (1 min average)", "CPU (Minutenmittel)"),
    ("RAM (1 min average)", "RAM (Minutenmittel)"),
    (
        "Response time (1 min maximum)",
        "Reaktionszeit (Minutenmaximum)",
    ),
    ("Average {}", "Mittelwert {}"),
    ("Peak", "Höchstwert"),
    ("Select peak", "Höchstwert auswählen"),
    (
        "Double-click to unpin · Left / Right to step through samples",
        "Doppelklick löst die Fixierung · Links / Rechts wechselt den Messpunkt",
    ),
    // Time
    ("Live", "Live"),
    ("Back to live view (Esc)", "Zurück zur Live-Ansicht (Esc)"),
    ("Recording, {} ago", "Aufzeichnung, vor {}"),
    ("Resume (Space)", "Fortsetzen (Leertaste)"),
    ("Pause (Space)", "Anhalten (Leertaste)"),
    ("Now", "Jetzt"),
    ("Back to now (Esc)", "Zurück zum Jetzt (Esc)"),
    ("now", "jetzt"),
    ("end", "Ende"),
    // Process termination
    ("End {}?", "{} beenden?"),
    (
        "{} processes end immediately. Unsaved data is lost.",
        "{} Prozesse enden sofort. Nicht gespeicherte Daten gehen verloren.",
    ),
    ("Frees ports: {}", "Gibt Ports frei: {}"),
    (
        "{} protected system processes stay running.",
        "{} geschützte Systemprozesse laufen weiter.",
    ),
    ("Cancel", "Abbrechen"),
    (
        "1 process ends immediately. Unsaved data is lost.",
        "1 Prozess endet sofort. Nicht gespeicherte Daten gehen verloren.",
    ),
    (
        "1 protected system process stays running.",
        "1 geschützter Systemprozess läuft weiter.",
    ),
    ("End process", "Prozess beenden"),
    ("{}: 1 process", "{}: 1 Prozess"),
    ("End {} processes", "{} Prozesse beenden"),
    ("Ended", "Beendet"),
    ("{}: {} processes", "{}: {} Prozesse"),
    (
        "{}: {} processes, {} failed ({})",
        "{}: {} Prozesse, {} fehlgeschlagen ({})",
    ),
    // Details
    ("Close (Esc)", "Schließen (Esc)"),
    ("No longer running", "Läuft nicht mehr"),
    (
        "The agent that started this has ended or could not be found",
        "Der Agent, der das gestartet hat, ist beendet oder wurde nicht gefunden",
    ),
    ("Agent session", "Agent-Sitzung"),
    (
        "Session ID the agent passes to the programs it starts. It identifies the session in the agent's own history.",
        "Sitzungskennung, die der Agent an seine Programme weitergibt. Unter ihr findet sich die Sitzung im Verlauf des Agenten.",
    ),
    ("Read", "Lesen"),
    ("Write", "Schreiben"),
    ("Hard faults", "Hard Faults"),
    ("Threads", "Threads"),
    ("Connections", "Verbindungen"),
    ("Listening", "Lauscht"),
    ("Unthrottle", "Nicht mehr drosseln"),
    (
        "Restore normal priority",
        "Normale Priorität wiederherstellen",
    ),
    ("Throttle", "Drosseln"),
    (
        "Efficiency mode and lowest priority. Keeps running, uses less.",
        "Effizienzmodus und niedrigste Priorität. Läuft weiter und braucht weniger.",
    ),
    ("Unthrottled", "Nicht mehr gedrosselt"),
    ("Throttled", "Gedrosselt"),
    ("Resume", "Fortsetzen"),
    ("Suspend", "Pausieren"),
    ("Resumed", "Fortgesetzt"),
    ("Suspended", "Pausiert"),
    ("End…", "Beenden…"),
    (
        "Only available in the live view",
        "Nur in der Live-Ansicht möglich",
    ),
    ("Protected system process", "Geschützter Systemprozess"),
    ("Started by", "Gestartet von"),
    ("Location", "Speicherort"),
    ("Show in Explorer", "Im Explorer zeigen"),
    ("Command line", "Befehlszeile"),
    ("Copy", "Kopieren"),
    ("Copied", "Kopiert"),
    ("Details", "Details"),
    ("Copy PID", "PID kopieren"),
    ("Copy command line", "Befehlszeile kopieren"),
    // History
    (
        "This period is no longer recorded",
        "Dieser Zeitraum ist nicht mehr aufgezeichnet",
    ),
    ("By application", "Je Anwendung"),
    ("Incidents, last 24 h", "Vorfälle, letzte 24 h"),
    ("No data in this period", "Keine Daten in diesem Zeitraum"),
    ("{}\n{}, {} ago", "{}\n{}, vor {}"),
    ("None in {} recorded", "Keine in {} Aufzeichnung"),
    ("Hang", "Hänger"),
    ("Heat load", "Wärmelast"),
    ("{} ago", "vor {}"),
    // Overview
    ("Starting capture", "Erfassung startet"),
    ("All clear", "Alles in Ordnung"),
    ("Dismiss", "Schließen"),
    (
        "No incidents in the last 24 h",
        "Keine Vorfälle in den letzten 24 h",
    ),
    ("Last incident {} ago  ›", "Letzter Vorfall vor {}  ›"),
    (
        "Click to inspect. Largest consumer at the same time: a likely cause, not proof.",
        "Klicken zum Ansehen. Größter Verbraucher zur selben Zeit: eine wahrscheinliche Ursache, kein Beweis.",
    ),
    (
        "Click to inspect. Measured directly.",
        "Klicken zum Ansehen. Direkt gemessen.",
    ),
    (
        "Click to open the resource.",
        "Klicken, um die Ressource zu öffnen.",
    ),
    ("Show fewer", "Weniger zeigen"),
    ("+{} more", "+{} weitere"),
    ("Copy report", "Bericht kopieren"),
    ("Report copied", "Bericht kopiert"),
    ("Disk latency", "Disk-Latenz"),
    ("Response time", "Reaktionszeit"),
    (
        "How late a thread at normal priority starts when it is due. Checked every 50 ms, the worst value per second is shown. Above 25 ms (dashed line) input and windows start to lag.",
        "Wie spät ein Thread mit normaler Priorität startet, wenn er an der Reihe ist. Alle 50 ms geprüft, angezeigt wird der schlechteste Wert je Sekunde. Über 25 ms (gestrichelte Linie) reagieren Eingaben und Fenster spürbar verzögert.",
    ),
    (
        "Average time a read or write takes on the slowest drive, or a small test read by the app if that takes longer.",
        "Durchschnittliche Dauer eines Lese- oder Schreibzugriffs auf dem langsamsten Laufwerk, oder eines kleinen Testlesens der App, wenn das länger dauert.",
    ),
    ("Scheduler delay", "Scheduler-Verzögerung"),
    ("Apps & sessions", "Apps & Sitzungen"),
    ("Process tree", "Prozessbaum"),
    ("Single processes", "Einzelprozesse"),
    (
        "Every process on its own line",
        "Jeder Prozess in einer eigenen Zeile",
    ),
    (
        "Parents and children as Windows started them",
        "Eltern und Kinder, wie Windows sie gestartet hat",
    ),
    (
        "Programs, agent sessions and system, similar processes combined",
        "Programme, Agent-Sitzungen und System, gleichartige Prozesse zusammengefasst",
    ),
    ("Running for", "Läuft seit"),
    ("Working directory", "Arbeitsverzeichnis"),
    ("Open in Explorer", "Im Explorer öffnen"),
    (
        "Read when the agent started. A hint to the project; the agent may have changed folders since.",
        "Beim Start des Agenten gelesen. Ein Hinweis auf das Projekt; der Agent kann den Ordner seither gewechselt haben.",
    ),
    ("Apps", "Apps"),
    ("Agents", "Agenten"),
    ("System & services", "System & Dienste"),
    ("{} groups · {} processes", "{} Gruppen · {} Prozesse"),
    ("I/O bars 0–{}", "I/O-Balken 0–{}"),
    (
        "CPU and GPU bars refer to 100 %, memory to installed RAM, read and write to this shared scale.",
        "CPU- und GPU-Balken beziehen sich auf 100 %, Speicher auf den eingebauten RAM, Lesen und Schreiben auf diese gemeinsame Skala.",
    ),
    (
        "Memory by process group",
        "Arbeitsspeicher nach Prozessgruppe",
    ),
    ("Map", "Karte"),
    ("Include free RAM", "Freien RAM einbeziehen"),
    ("RAM by process group", "RAM nach Prozessgruppe"),
    (
        "Show all installed RAM: processes, memory not attributed to a process (system, cache) and free memory.",
        "Zeigt den ganzen eingebauten Arbeitsspeicher: Prozesse, keinem Prozess zugeordneten Speicher (System, Cache) und freien Speicher.",
    ),
    (
        "Not attributed (system, cache)",
        "Nicht zugeordnet (System, Cache)",
    ),
    ("List", "Liste"),
    ("Recording", "Aufzeichnung"),
    ("Paused", "Angehalten"),
    ("Disk", "Disk"),
    ("Net", "Netz"),
    ("RAM", "RAM"),
    ("Open page", "Seite öffnen"),
    ("Memory pressure", "Speicherdruck"),
    ("No memory pressure", "Kein Speicherdruck"),
    ("No queue", "Keine Warteschlange"),
    ("Queue {}", "Warteschlange {}"),
    ("I/O latency · {}", "I/O-Latenz · {}"),
    ("{} ms late", "{} ms zu spät"),
    (
        "Click or drag to inspect a moment",
        "Klicken oder ziehen, um einen Zeitpunkt anzusehen",
    ),
    ("Top consumers", "Größte Verbraucher"),
    ("All processes ›", "Alle Prozesse ›"),
    // Processes
    (
        "Name, PID or command line   ( / )",
        "Name, PID oder Befehlszeile   ( / )",
    ),
    ("Clear", "Leeren"),
    ("{} processes", "{} Prozesse"),
    // Resources
    ("Nothing notable", "Nichts Auffälliges"),
    ("{}, {} threads, up {}", "{}, {} Threads, läuft seit {}"),
    ("{} threads, up {}", "{} Threads, läuft seit {}"),
    ("Load", "Last"),
    ("Clock", "Takt"),
    ("Threads waiting", "Wartende Threads"),
    ("Performance limit", "Leistungsgrenze"),
    ("Process starts", "Prozessstarts"),
    ("Thermal zone", "Thermalzone"),
    ("Timer delay", "Timer-Verzug"),
    ("Top by CPU", "Größte CPU-Verbraucher"),
    ("Waiting", "Wartend"),
    ("In use", "Belegt"),
    ("Available", "Verfügbar"),
    ("Committed", "Zugesichert"),
    ("Paging in", "Einlagerung"),
    ("Paging out", "Auslagerung"),
    ("Top by memory", "Größte Speicherverbraucher"),
    ("Private", "Privat"),
    ("Free", "Frei"),
    ("Queue", "Queue"),
    ("Latency", "Latenz"),
    ("Busy", "Aktiv"),
    (
        "Show only this drive in the charts",
        "Nur dieses Laufwerk in den Diagrammen zeigen",
    ),
    ("Throughput", "Durchsatz"),
    ("Top by I/O", "Größte I/O-Verbraucher"),
    ("No GPU sensors available", "Keine GPU-Sensoren verfügbar"),
    ("Temperature", "Temperatur"),
    ("Fan", "Lüfter"),
    ("Power", "Leistung"),
    ("Top by GPU", "Größte GPU-Verbraucher"),
    ("Listening ports", "Lauschende Ports"),
    ("Top by connections", "Die meisten Verbindungen"),
    // Storage
    ("Stop", "Stopp"),
    ("Rescan", "Neu scannen"),
    ("Scan", "Scannen"),
    ("Runs at low priority", "Läuft mit niedriger Priorität"),
    ("Scanned {} ago", "Gescannt vor {}"),
    ("{} of {} used, {} free", "{} von {} belegt, {} frei"),
    (
        "See what fills this drive",
        "Sehen, was dieses Laufwerk füllt",
    ),
    ("{} files so far", "Bisher {} Dateien"),
    ("Smaller items", "Kleinere Einträge"),
    ("{} files", "{} Dateien"),
    ("Open", "Öffnen"),
    ("Writing now", "Schreibt gerade"),
    // Findings
    ("CPU saturated", "CPU ausgelastet"),
    ("Memory low", "Speicher knapp"),
    ("Commit limit near", "Commit-Grenze nah"),
    ("Kernel or driver load", "Kernel- oder Treiberlast"),
    ("Process storm", "Prozess-Sturm"),
    ("GPU and VRAM full", "GPU und VRAM voll"),
    ("Sustained CPU load", "Anhaltende CPU-Last"),
    ("GPU heat load", "GPU-Wärmelast"),
    ("CPU heat load", "CPU-Wärmelast"),
    ("CPU throttled", "CPU gedrosselt"),
    (
        "Slow response, cause unknown",
        "Langsame Reaktion, Ursache unbekannt",
    ),
    ("Capture incomplete", "Erfassung unvollständig"),
    ("Top consumer", "Größter Verbraucher"),
    ("Foreground", "Vordergrund"),
    ("Window", "Fenster"),
    ("Waiting for", "Wartet auf"),
    ("Resource", "Ressource"),
    ("DPC and interrupts", "DPC und Interrupts"),
    ("High priority timer", "Timer hoher Priorität"),
    ("Most frequent", "Am häufigsten"),
    ("Not attributed", "Nicht zugeordnet"),
    ("Most seen starts from", "Meiste gesehene Starts von"),
    ("Capture", "Erfassung"),
    (
        "Basic, short-lived processes are not measured",
        "Basis, kurzlebige Prozesse nicht gemessen",
    ),
    ("CPU, 2 min average", "CPU, Mittel über 2 min"),
    ("GPU fan", "GPU-Lüfter"),
    ("CPU fan", "CPU-Lüfter"),
    ("GPU power", "GPU-Leistung"),
    ("Normal priority timer", "Timer normaler Priorität"),
    ("Disk probe", "Disk-Messung"),
    ("Shell response", "Reaktion der Shell"),
    ("Lost events", "Verlorene Events"),
    (
        "The processor was 85 % busy or more over the last seconds. Programs wait for computing time and react late. Not attributed is CPU time that no measured process explains, such as processes that started and ended between two measurements; a process storm at the same time is only a hint where it may come from, and its most frequent starter counts only the starts Lumon saw as processes.",
        "Der Prozessor war in den letzten Sekunden zu 85 % oder mehr ausgelastet. Programme warten auf Rechenzeit und reagieren verzögert. Nicht zugeordnet ist CPU-Zeit, die kein gemessener Prozess erklärt, etwa Prozesse, die zwischen zwei Messungen starteten und endeten; ein gleichzeitiger Prozess-Sturm ist nur ein Hinweis, woher sie kommen kann, und sein häufigster Starter zählt nur die Starts, die Lumon als Prozess sah.",
    ),
    (
        "Only 5 % of RAM or less is free, or less than 15 % while Windows reads a lot back from the page file. Programs slow down because their data is swapped out.",
        "Nur noch 5 % des Arbeitsspeichers oder weniger sind frei, oder unter 15 %, während Windows viel aus der Auslagerungsdatei zurückliest. Programme werden langsam, weil ihre Daten ausgelagert sind.",
    ),
    (
        "Programs have reserved 90 % or more of what RAM and page file can hold. At the limit, programs fail to get memory and may crash.",
        "Programme haben 90 % oder mehr dessen zugesichert bekommen, was Arbeitsspeicher und Auslagerungsdatei fassen. An der Grenze bekommen Programme keinen Speicher mehr und können abstürzen.",
    ),
    (
        "An access on this drive takes 30 ms or more on average, or the app's small test read takes 100 ms or more. Programs waiting for the drive stall.",
        "Ein Zugriff auf dieses Laufwerk dauert im Mittel 30 ms oder länger, oder das kleine Testlesen der App 100 ms oder länger. Programme, die auf das Laufwerk warten, stocken.",
    ),
    (
        "Drivers and hardware interrupts take 15 % of the CPU or more, or high-priority threads start late although the CPU is not full. Usually a driver or device is the cause.",
        "Treiber und Hardware-Interrupts belegen 15 % der CPU oder mehr, oder Threads mit hoher Priorität starten verspätet, obwohl die CPU nicht voll ist. Meist ist ein Treiber oder Gerät die Ursache.",
    ),
    (
        "20 or more new processes start per second. Every start costs CPU and disk time. Often a script, build or updater starting programs in a loop; listed are who starts them and the most frequent program.",
        "20 oder mehr neue Prozesse starten pro Sekunde. Jeder Start kostet CPU- und Datenträgerzeit. Oft startet ein Skript, Build oder Updater Programme in einer Schleife; aufgeführt sind, wer sie startet, und das häufigste Programm.",
    ),
    (
        "The window in front has stopped handling input; Windows marks it as not responding. Listed is what it waits for, if known.",
        "Das Fenster im Vordergrund verarbeitet keine Eingaben mehr; Windows zeigt es als „Keine Rückmeldung“. Aufgeführt ist, worauf es wartet, falls bekannt.",
    ),
    (
        "Graphics load and video memory are both at 95 % or more. Games and video stutter, other programs drawing with the GPU slow down.",
        "Grafiklast und Grafikspeicher liegen beide bei 95 % oder mehr. Spiele und Videos ruckeln, andere Programme, die mit der GPU zeichnen, werden langsamer.",
    ),
    (
        "The CPU averaged 40 % load or more over the last two minutes, or is at 85 °C or more. That is what makes fans loud; listed is who causes the load.",
        "Die CPU war in den letzten zwei Minuten im Mittel zu 40 % oder mehr ausgelastet oder ist 85 °C oder heißer. Das macht die Lüfter laut; aufgeführt ist, wer die Last verursacht.",
    ),
    (
        "The graphics card is at 80 °C or more, or its fan runs at 60 % or more.",
        "Die Grafikkarte ist 80 °C oder heißer, oder ihr Lüfter läuft mit 60 % oder mehr.",
    ),
    (
        "The processor runs below 95 % of its rated performance, usually because of heat or a power limit.",
        "Der Prozessor läuft unter 95 % seiner Nennleistung, meist wegen Wärme oder einer Leistungsgrenze.",
    ),
    (
        "Windows dropped some process events, so counts of started processes can be too low.",
        "Windows hat einige Prozessereignisse verworfen; die Zahl gestarteter Prozesse kann daher zu niedrig sein.",
    ),
    (
        "The system reacts late (timer, test read or taskbar answer slowly), but no resource is clearly overloaded.",
        "Das System reagiert verzögert (Timer, Testlesen oder Taskleiste antworten langsam), aber keine Ressource ist eindeutig überlastet.",
    ),
    (
        "AI agent: a coding assistant such as Claude Code, Codex or OpenCode, recognized by its program name or command line. The programs it starts are grouped under its session.",
        "KI-Agent: ein Programmierassistent wie Claude Code, Codex oder OpenCode, erkannt am Programmnamen oder an der Kommandozeile. Was er startet, steht gesammelt unter seiner Sitzung.",
    ),
    (
        "Without agent: an agent session started these programs, but the agent has ended or could not be found. The programs are still running.",
        "Ohne Agent: Eine Agent-Sitzung hat diese Programme gestartet, der Agent ist aber beendet oder wurde nicht gefunden. Die Programme laufen noch.",
    ),
    (
        "Private memory in RAM (private working set), as in the lists and in Task Manager.",
        "Privater Speicher im RAM (privater Arbeitssatz), wie in den Listen und im Task-Manager.",
    ),
    (
        "Private memory the processes have reserved, including what Windows has moved to the page file or compressed. Usually larger than the memory in RAM.",
        "Privater Speicher, den die Prozesse zugesichert bekommen haben, auch was Windows in die Auslagerungsdatei verschoben oder komprimiert hat. Meist größer als der Speicher im RAM.",
    ),
    ("Course", "Verlauf"),
    ("All incidents", "Alle Vorfälle"),
    (
        "Back to the list and to live data (Esc)",
        "Zurück zur Liste und zu den Live-Daten (Esc)",
    ),
    ("Newer ›", "Neuer ›"),
    ("‹ Older", "‹ Älter"),
    ("Next incident", "Nächster Vorfall"),
    ("Previous incident", "Vorheriger Vorfall"),
    ("{} of {}", "{} von {}"),
    ("lasted {}", "dauerte {}"),
    ("largest consumer {}", "größter Verbraucher {}"),
    ("Incident", "Vorfall"),
    ("At the chosen moment", "Zum gewählten Zeitpunkt"),
    (
        "{} before the end of the course",
        "{} vor dem Ende des Verlaufs",
    ),
    (
        "Nothing notable at this moment",
        "Zu diesem Zeitpunkt nichts Auffälliges",
    ),
    ("measured directly", "direkt gemessen"),
    (
        "at the same time, likely but not proven",
        "zur selben Zeit, wahrscheinlich, aber nicht bewiesen",
    ),
    (
        "Click or drag in the course to choose a moment. It also applies on the other pages.",
        "Im Verlauf klicken oder ziehen, um einen Zeitpunkt zu wählen. Er gilt auch auf den anderen Seiten.",
    ),
    ("Top by traffic", "Top nach Datenverkehr"),
    (
        "Data volume per process needs full capture: Settings → Capture permissions.",
        "Datenmengen je Prozess brauchen die vollständige Erfassung: Einstellungen → Erfassungsrechte.",
    ),
    (
        "Show “All clear” when nothing is notable",
        "„Alles in Ordnung“ anzeigen, wenn nichts auffällt",
    ),
    (
        "Findings always appear, whatever this setting says.",
        "Befunde erscheinen immer, unabhängig von dieser Einstellung.",
    ),
    ("Since {}", "Seit {}"),
    ("Reading the recording …", "Aufzeichnung wird gelesen …"),
    ("Nothing recorded yet", "Noch nichts aufgezeichnet"),
    (
        "Click to view these 10 minutes",
        "Klicken, um diese 10 Minuten anzusehen",
    ),
    ("No data", "Keine Daten"),
    (
        "Timeline of the last 24 hours",
        "Zeitleiste der letzten 24 Stunden",
    ),
    ("last {}", "letzte {}"),
    ("Events in the period", "Ereignisse im Zeitraum"),
    ("Events, last 24 h", "Ereignisse, letzte 24 h"),
    ("{} events", "{} Ereignisse"),
    ("Show all of the last 24 h", "Alle der letzten 24 h zeigen"),
    ("Event or process", "Ereignis oder Prozess"),
    ("All", "Alle"),
    ("Hangs", "Hänger"),
    ("Bundle repeats", "Wiederholungen bündeln"),
    (
        "Combines the same event when it recurs within 30 minutes.",
        "Fasst dasselbe Ereignis zusammen, wenn es innerhalb von 30 Minuten wiederkehrt.",
    ),
    (
        "No events match the filter",
        "Kein Ereignis passt zum Filter",
    ),
    ("Today", "Heute"),
    ("Yesterday", "Gestern"),
    (
        "Only possible on this computer",
        "Nur auf diesem Rechner möglich",
    ),
    ("This computer", "Dieser Rechner"),
    (
        "Computer shown. Values, lists and history below belong to it.",
        "Gezeigter Rechner. Werte, Listen und Verlauf darunter gehören zu ihm.",
    ),
    (
        "The storage map is available for this computer only.",
        "Die Speicherkarte gibt es nur für diesen Rechner.",
    ),
    ("From background recording", "Aus der Hintergrundaufnahme"),
    (
        "Another process of this program captures. This window shows its values instead of measuring twice.",
        "Ein anderer Prozess dieses Programms erfasst. Dieses Fenster zeigt seine Werte, statt doppelt zu messen.",
    ),
    (
        "Capture in another session",
        "Erfassung in einer anderen Sitzung",
    ),
    (
        "The values come from a capture running in another Windows session of this user. Response times refer to that session.",
        "Die Werte stammen aus einer Erfassung in einer anderen Windows-Sitzung dieses Benutzers. Reaktionszeiten beziehen sich auf jene Sitzung.",
    ),
    (
        "Capture belongs to another user",
        "Erfassung gehört einem anderen Benutzer",
    ),
    (
        "Another user's copy of this program captures on this computer. Its values are not readable here.",
        "Das Programm eines anderen Benutzers erfasst auf diesem Rechner. Seine Werte sind hier nicht lesbar.",
    ),
    (
        "Background recording is another version",
        "Hintergrundaufnahme ist eine andere Version",
    ),
    (
        "It was asked to hand over. If it keeps running, restart it or this computer.",
        "Sie wurde um Abgabe gebeten. Läuft sie weiter, sie oder den Rechner neu starten.",
    ),
    ("Connecting to capture…", "Verbinde mit der Erfassung …"),
    (
        "Another process captures; its values arrive in a moment.",
        "Ein anderer Prozess erfasst; seine Werte kommen gleich.",
    ),
    ("Process not found", "Prozess nicht gefunden"),
    ("Capture not responding", "Erfassung reagiert nicht"),
    (
        "The process that captures is still running but sends no new values. The values shown are out of date.",
        "Der erfassende Prozess läuft noch, liefert aber keine neuen Werte. Die gezeigten Werte sind veraltet.",
    ),
    ("Background recording off", "Hintergrundaufnahme aus"),
    (
        "Background recording restarted",
        "Hintergrundaufnahme neu gestartet",
    ),
    ("Restart", "Neu starten"),
    ("Restarting…", "Startet neu …"),
    (
        "Ends the running background recording and starts the version next to this program, for example after an update.",
        "Beendet die laufende Hintergrundaufnahme und startet die Version neben diesem Programm, etwa nach einem Update.",
    ),
    (
        "Applies to your Windows account. No administrator rights needed. Turning it off ends the running recording right away.",
        "Gilt für dein Windows-Konto, ohne Adminrechte. Ausschalten beendet die laufende Aufnahme sofort.",
    ),
    (
        "The running background recording could not be ended. Sign out and in again.",
        "Die laufende Hintergrundaufnahme ließ sich nicht beenden. Bitte ab- und wieder anmelden.",
    ),
    ("Extensions", "Erweiterungen"),
    (
        "No extensions installed.",
        "Keine Erweiterungen installiert.",
    ),
    ("{}: not readable ({})", "{}: nicht lesbar ({})"),
    ("Off", "Aus"),
    ("Starting…", "Startet …"),
    ("Stopping…", "Wird beendet …"),
    (
        "This period was not loaded",
        "Dieser Zeitraum wurde nicht geladen",
    ),
    (
        "not recorded on this computer",
        "auf diesem Rechner nicht aufgezeichnet",
    ),
    (
        "nothing recorded in this period",
        "in diesem Zeitraum nichts aufgezeichnet",
    ),
    ("answer cut at 8 MiB", "Antwort bei 8 MiB gekürzt"),
    (
        "answer dropped: the app is not keeping up",
        "Antwort verworfen: die App kommt nicht nach",
    ),
    ("period not accepted", "Zeitraum nicht angenommen"),
    ("unknown kind of query", "unbekannte Art der Abfrage"),
    ("not connected", "nicht verbunden"),
    ("not accepting computers", "nimmt keine Rechner an"),
    ("no answer from the computer", "keine Antwort vom Rechner"),
    ("answer too large", "Antwort zu groß"),
    ("Incomplete: {}", "Unvollständig: {}"),
    ("Incomplete", "Unvollständig"),
    (
        "This computer reports no CPU temperature or fans.",
        "Dieser Rechner meldet keine CPU-Temperatur und keine Lüfter.",
    ),
    (
        "On Linux the app reads /proc once a second. Processes that start and end between two readings are missed; the app records only while it is open.",
        "Unter Linux liest die App /proc einmal je Sekunde. Prozesse, die zwischen zwei Messungen starten und enden, fehlen; aufgezeichnet wird nur, solange die App offen ist.",
    ),
    (
        "too many processes in this period; the rest is missing",
        "zu viele Prozesse in diesem Zeitraum; der Rest fehlt",
    ),
    (
        "some entries were too large to send",
        "einige Einträge waren zu groß zum Senden",
    ),
    (
        "the recording could not be read",
        "die Aufzeichnung ließ sich nicht lesen",
    ),
    ("offline", "offline"),
    (
        "The computer restarted in this period; only the part around the chosen time is shown",
        "Der Rechner wurde in diesem Zeitraum neu gestartet; gezeigt wird nur der Teil um den gewählten Zeitpunkt",
    ),
    ("just now", "gerade eben"),
    ("{} min ago", "vor {} min"),
    ("{} h ago", "vor {} h"),
    ("{} days ago", "vor {} Tagen"),
    ("Accepting computers on {}", "Nimmt Rechner an auf {}"),
    ("Not accepting computers", "Nimmt keine Rechner an"),
    (
        "{} ({}) asks to send its data · key {}",
        "{} ({}) möchte seine Daten senden · Schlüssel {}",
    ),
    ("Allow", "Zulassen"),
    ("Reject", "Ablehnen"),
    (
        "Allow only if the key matches the one the runner shows in its log.",
        "Nur zulassen, wenn der Schlüssel mit dem im Protokoll des Runners übereinstimmt.",
    ),
    ("connected", "verbunden"),
    ("last connected {}", "zuletzt verbunden {}"),
    ("{} · key {}", "{} · Schlüssel {}"),
    (
        "Revoke access for this computer?",
        "Zugriff für diesen Rechner entziehen?",
    ),
    ("Revoke", "Entziehen"),
    ("Keep", "Behalten"),
    ("Revoke access…", "Zugriff entziehen …"),
    ("Add computer…", "Rechner hinzufügen …"),
    (
        "Invitation, valid for {} min and only once. It is a secret: transfer it only over a trusted connection.",
        "Einladung, {} min und nur einmal gültig. Sie ist ein Geheimnis: nur über eine vertrauenswürdige Verbindung übertragen.",
    ),
    ("Cancel invitation", "Einladung verwerfen"),
    (
        "First start on this PC: scripts\\runner-service.ps1 -Action Pair -Target user@host. It waits until you press Copy here, takes the invitation from the clipboard and empties it.",
        "Zuerst auf diesem PC starten: scripts\\runner-service.ps1 -Action Pair -Target benutzer@host. Es wartet, bis hier Kopieren gedrückt wird, übernimmt die Einladung aus der Zwischenablage und leert sie.",
    ),
    (
        "its id is used by more than one folder; none of them starts",
        "ihre ID steht in mehreren Ordnern; keiner davon startet",
    ),
    (
        "not part of this release; not started",
        "gehört nicht zu diesem Release; nicht gestartet",
    ),
    (
        "differs from this release; not started",
        "weicht von diesem Release ab; nicht gestartet",
    ),
    ("Running · {} % CPU · {}", "Läuft · {} % CPU · {}"),
    ("Running", "Läuft"),
    ("Restarting shortly: {}", "Startet gleich neu: {}"),
    ("Stopped: {}", "Angehalten: {}"),
    (
        "Extensions run as separate processes without administrator rights and end with this program. Computers they report appear in the computer switcher.",
        "Erweiterungen laufen als eigene Prozesse ohne Adminrechte und enden mit diesem Programm. Rechner, die sie melden, erscheinen in der Rechnerauswahl.",
    ),
    ("{} · offline", "{} · offline"),
    ("What is causing the load?", "Was verursacht die Last?"),
    (
        "Measures for 5 s which threads keep the logical processors busy and where their processes come from. Nothing keeps running afterwards.",
        "Misst 5 s lang, welche Threads die logischen Prozessoren beschäftigen und woher ihre Prozesse stammen. Danach läuft nichts weiter.",
    ),
    ("Analysis", "Analyse"),
    (
        "Not available with sample data",
        "Mit Beispieldaten nicht verfügbar",
    ),
    (
        "Analysis finished: the result is under Analysis",
        "Analyse fertig: Das Ergebnis steht unter Analyse",
    ),
    (
        "Analysis failed: see Analysis",
        "Analyse fehlgeschlagen: siehe Analyse",
    ),
    (
        "Busy logical processors and the threads that keep them busy",
        "Ausgelastete logische Prozessoren und die Threads, die sie beschäftigen",
    ),
    (
        "For each busy process: who started it, its command line and working directory, as far as the capture knows",
        "Für jeden beteiligten Prozess: wer ihn gestartet hat, seine Befehlszeile und sein Arbeitsverzeichnis, so weit die Erfassung es weiß",
    ),
    (
        "What stays unexplained, marked as a hint or as not measurable",
        "Was offen bleibt, gekennzeichnet als Hinweis oder als nicht messbar",
    ),
    (
        "Other pages stay usable meanwhile; the result appears here. Cancel stops the measurement at once.",
        "Andere Seiten bleiben währenddessen nutzbar; das Ergebnis erscheint hier. „Abbrechen“ beendet die Messung sofort.",
    ),
    (
        "Measures for 5 s on request, then stops.",
        "Misst auf Knopfdruck 5 s lang, dann endet die Messung.",
    ),
    ("Last result from {}", "Letztes Ergebnis von {}"),
    (
        "The last measurement failed.",
        "Die letzte Messung ist fehlgeschlagen.",
    ),
    ("Open analysis", "Analyse öffnen"),
    ("Result", "Ergebnis"),
    (
        "Where the processor time went",
        "Wofür die Prozessorzeit verwendet wurde",
    ),
    ("Drivers", "Treiber"),
    ("Idle", "Leerlauf"),
    ("Busiest threads", "Threads mit der meisten Last"),
    (
        "No thread used 5 % of a logical processor or more.",
        "Kein Thread nutzte 5 % eines logischen Prozessors oder mehr.",
    ),
    (
        "Choose a process to see where it comes from.",
        "Einen Prozess wählen, um zu sehen, woher er stammt.",
    ),
    ("Belongs to", "Gehört zu"),
    ("not known", "nicht bekannt"),
    ("Show details", "Details zeigen"),
    (
        "Opens the details of this process beside the analysis",
        "Öffnet die Details dieses Prozesses neben der Analyse",
    ),
    ("Still running", "Läuft noch"),
    ("Ended since the measurement", "Seit der Messung beendet"),
    (
        "Ended; PID {} now belongs to another process",
        "Beendet; PID {} gehört jetzt einem anderen Prozess",
    ),
    (
        "Origin not known: the capture has no record of this process, so it cannot say who started it.",
        "Herkunft nicht bekannt: Die Erfassung kennt diesen Prozess nicht und kann nicht sagen, wer ihn gestartet hat.",
    ),
    ("No parent process", "Kein Elternprozess"),
    ("… {} more above", "… {} weitere darüber"),
    (
        "Programs in between not known. The agent session leads on to:",
        "Programme dazwischen nicht bekannt. Die Agentensitzung führt weiter zu:",
    ),
    (
        "Above that: PID {}, not known to the capture (ended or never seen)",
        "Darüber: PID {}, der Erfassung nicht bekannt (beendet oder nie gesehen)",
    ),
    ("Started", "Gestartet"),
    ("{} before the measurement ended", "{} vor Ende der Messung"),
    (
        "Recorded for exactly this process (PID and start time). The start chain shows which processes started it; it does not prove which of them caused its load.",
        "Festgehalten für genau diesen Prozess (PID und Startzeit). Die Startkette zeigt, welche Prozesse ihn gestartet haben; sie belegt nicht, welcher davon seine Last verursacht hat.",
    ),
    ("Analyze now", "Jetzt analysieren"),
    (
        "Only for live data of this computer",
        "Nur für aktuelle Daten dieses Rechners",
    ),
    ("Measuring … {} of {} s", "Misst … {} von {} s"),
    ("Stop measuring now", "Messung jetzt beenden"),
    (
        "Measured for {} s until {} ({} ago)",
        "{} s gemessen bis {} (vor {})",
    ),
    ("Measure again", "Erneut messen"),
    ("Measurement failed: {}", "Messung fehlgeschlagen: {}"),
    ("Measurement ended", "Messung beendet"),
    ("Full logical processors", "Volle logische Prozessoren"),
    (
        "Threads with a whole processor",
        "Threads mit ganzem Prozessor",
    ),
    ("Cost of the analysis", "Aufwand der Analyse"),
    ("{} ms CPU", "{} ms CPU"),
    (
        "No logical processor was close to full load during the measurement.",
        "Während der Messung war kein logischer Prozessor annähernd voll ausgelastet.",
    ),
    (
        "No logical processor stayed full, although single threads each used about a whole one.",
        "Kein logischer Prozessor blieb voll, obwohl einzelne Threads jeweils etwa einen ganzen nutzten.",
    ),
    (
        "A measured cause is shown for every full logical processor.",
        "Für jeden vollen logischen Prozessor ist eine gemessene Ursache genannt.",
    ),
    (
        "A measured cause is shown for some of the full logical processors; for the others only possible causes are known.",
        "Für einen Teil der vollen logischen Prozessoren ist eine gemessene Ursache genannt; für die übrigen sind nur mögliche Ursachen bekannt.",
    ),
    (
        "Which thread keeps the full logical processors busy is not measurable. Possible causes are the threads below that use about a whole processor.",
        "Welcher Thread die vollen logischen Prozessoren beschäftigt, ist nicht messbar. Mögliche Ursachen sind die Threads unten, die etwa einen ganzen Prozessor nutzen.",
    ),
    (
        "No single cause of the full logical processors is measurable. Possible are several threads together, threads that ended during the measurement, or drivers.",
        "Für die vollen logischen Prozessoren ist keine einzelne Ursache messbar. Möglich sind mehrere Threads zusammen, während der Messung beendete Threads oder Treiber.",
    ),
    (
        "A thread runs on only one processor at a time, so a thread working without pause can keep one processor busy.",
        "Ein Thread läuft immer nur auf einem Prozessor zugleich; rechnet er ohne Pause, kann er einen Prozessor voll beschäftigen.",
    ),
    (
        "Windows does not report on which processor a thread runs. Measured are the times of each thread and processor and fixed processor assignments; a preferred processor is only a hint. Nothing keeps measuring after the analysis.",
        "Windows meldet nicht, auf welchem Prozessor ein Thread läuft. Gemessen sind die Zeiten je Thread und Prozessor und feste Prozessorzuordnungen; ein bevorzugter Prozessor ist nur ein Hinweis. Nach der Analyse misst nichts weiter.",
    ),
    (
        "Measured are the times of each thread and processor and where a thread ran at each check. Between checks it can change processors. Nothing keeps measuring after the analysis.",
        "Gemessen sind die Zeiten je Thread und Prozessor und wo ein Thread bei jeder Prüfung lief. Dazwischen kann er den Prozessor wechseln. Nach der Analyse misst nichts weiter.",
    ),
    (
        "may only run here (measured)",
        "darf nur hier laufen (gemessen)",
    ),
    (
        "ran here at {} of {} checks (measured)",
        "lief hier bei {} von {} Prüfungen (gemessen)",
    ),
    (
        "Windows prefers this processor for it (hint)",
        "Windows bevorzugt für ihn diesen Prozessor (Hinweis)",
    ),
    (
        "{} % for drivers (DPC and interrupts, measured); which driver needs a kernel trace",
        "{} % für Treiber (DPC und Interrupts, gemessen); welcher Treiber, zeigt erst eine Kernel-Aufzeichnung",
    ),
    (
        "no single cause measurable",
        "keine einzelne Ursache messbar",
    ),
    (
        "possibly one of the threads below with a whole processor",
        "möglicherweise einer der Threads unten mit ganzem Prozessor",
    ),
    (
        "may only run on {} (measured); on which of them is not visible",
        "darf nur auf {} laufen (gemessen); auf welchem davon, ist nicht sichtbar",
    ),
    (
        "{} more threads with at least 5 % are counted but not listed",
        "{} weitere Threads ab 5 % sind mitgezählt, aber nicht aufgeführt",
    ),
    ("thread", "Thread"),
    ("Thread", "Thread"),
    (
        "Share of one logical processor",
        "Anteil eines logischen Prozessors",
    ),
    ("Processor", "Prozessor"),
    ("only {}", "nur {}"),
    ("{} ({} of {} checks)", "{} ({} von {} Prüfungen)"),
    ("changing", "wechselnd"),
    ("probably {} (hint)", "vermutlich {} (Hinweis)"),
    ("not visible", "nicht sichtbar"),
    (
        "All logical processors together were {} % busy: {} % in threads still running at the end, {} % in drivers. {} % no running thread explains: time of threads and processes that ended during the measurement, and measurement deviation.",
        "Alle logischen Prozessoren zusammen waren zu {} % beschäftigt: {} % in Threads, die am Ende noch liefen, {} % in Treibern. {} % erklärt kein laufender Thread: Zeit von Threads und Prozessen, die während der Messung endeten, und Messabweichung.",
    ),
    (
        "At the same time the capture counted about {} process starts per second.",
        "Gleichzeitig zählte die Erfassung etwa {} Prozessstarts je Sekunde.",
    ),
    (
        "Of the {} starts it saw as processes, {} came from {}, more than from any other known starter.",
        "Von den {} Starts, die sie als Prozess sah, kamen {} von {}, mehr als von jedem anderen bekannten Starter.",
    ),
    (
        "For the {} starts it saw as processes, the starter is not known.",
        "Für die {} Starts, die sie als Prozess sah, ist der Starter nicht bekannt.",
    ),
    (
        "It saw none of them as a process, so the starter is not known.",
        "Keinen davon sah sie als Prozess, daher ist der Starter nicht bekannt.",
    ),
    (
        "Short-lived processes are a possible source of the time not explained; that is a hint, not a measurement.",
        "Kurzlebige Prozesse sind eine mögliche Quelle der nicht erklärten Zeit; das ist ein Hinweis, keine Messung.",
    ),
    ("Tests", "Tests"),
    ("Rendering", "Rendern"),
    ("Build", "Build"),
    ("Checks", "Prüfung"),
    ("Server", "Server"),
    ("Installation", "Installation"),
    ("Subagent", "Unteragent"),
    ("Git", "Git"),
    ("Script", "Skript"),
    ("the agents themselves", "die Agenten selbst"),
    ("the agent itself", "der Agent selbst"),
    ("Shared by {} sessions", "Gemeinsam für {} Sitzungen"),
    (
        "Titles and tasks come from files on this computer. For other computers, only their programs are known.",
        "Titel und Aufgaben stammen aus Dateien auf diesem Rechner. Bei anderen Rechnern sind nur die Programme bekannt.",
    ),
    (
        "Titles and tasks are not recorded. For past moments, only the programs are known.",
        "Titel und Aufgaben werden nicht aufgezeichnet. Für vergangene Zeitpunkte sind nur die Programme bekannt.",
    ),
    (
        "The Agents extension is off. Without it, titles and tasks are missing.",
        "Die Erweiterung „Agents“ ist ausgeschaltet. Ohne sie fehlen Titel und Aufgaben.",
    ),
    (
        "The Agents extension stopped: {}. Titles and tasks are missing.",
        "Die Erweiterung „Agents“ wurde beendet: {}. Titel und Aufgaben fehlen.",
    ),
    (
        "The Agents extension restarts shortly: {}",
        "Die Erweiterung „Agents“ startet gleich neu: {}",
    ),
    ("Agents working", "Agenten bei der Arbeit"),
    ("Running tasks", "Laufende Aufgaben"),
    ("Memory of the agents", "Speicher der Agenten"),
    ("Who uses the computer", "Wer den Rechner auslastet"),
    ("Graphics cards", "Grafikkarten"),
    (
        "Programs and the whole processor are measured at slightly different times. Together, the programs come to more than its {}.",
        "Programme und der ganze Prozessor werden zu leicht verschiedenen Zeiten gemessen. Zusammen ergeben die Programme hier mehr als dessen {}.",
    ),
    ("Running for {}", "Läuft seit {}"),
    ("Further agents", "Weitere Agenten"),
    ("Other programs", "Andere Programme"),
    (
        "Not attributed: mostly programs that started and ended between two measurements.",
        "Nicht zugeordnet: vor allem Programme, die zwischen zwei Messungen begannen und endeten.",
    ),
    (
        "Not attributed: mostly programs that started and ended between two measurements. With administrator rights, Lumon captures such short programs too: Settings → Capture permissions.",
        "Nicht zugeordnet: vor allem Programme, die zwischen zwei Messungen begannen und endeten. Mit Administratorrechten erfasst Lumon auch solche kurzen Programme: Einstellungen → Erfassungsrechte.",
    ),
    ("Not known", "Nicht bekannt"),
    (
        "This recording does not tell which graphics card a program used. The loads cover all cards.",
        "Diese Aufzeichnung nennt nicht, welche Grafikkarte ein Programm nutzte. Die Werte gelten für alle Karten zusammen.",
    ),
    (
        "This computer does not report which programs use its graphics card.",
        "Dieser Rechner meldet nicht, welche Programme seine Grafikkarte nutzen.",
    ),
    (
        "Not attributed: load the graphics card reports without naming a program for it.",
        "Nicht zugeordnet: Last, zu der die Grafikkarte kein Programm nennt.",
    ),
    (
        "Programs can use different parts of the graphics card at the same time. Their loads then add up to more than the {} of the whole card.",
        "Programme können gleichzeitig verschiedene Teile der Grafikkarte nutzen. Zusammen ergeben sie dann mehr als die {} der ganzen Karte.",
    ),
    (
        "Agents hold {} of graphics memory.",
        "Agenten belegen {} Grafikspeicher.",
    ),
    ("Graphics memory", "Grafikspeicher"),
    ("Graphics memory {}", "Grafikspeicher {}"),
    (
        "Programs that have just ended · {}",
        "Gerade beendete Programme · {}",
    ),
    ("Working agents", "Arbeitende Agenten"),
    (
        "No agent is working right now.",
        "Gerade arbeitet kein Agent.",
    ),
    ("Still running without an agent", "Läuft ohne Agent weiter"),
    ("Idle agents ({})", "Agenten ohne Auftrag ({})"),
    ("No agent is running", "Kein Agent läuft"),
    (
        "As soon as Claude Code, Codex or another agent starts on this computer, it appears here with its tasks and their programs.",
        "Sobald Claude Code, Codex oder ein anderer Agent auf diesem Rechner startet, erscheint er hier mit seinen Aufgaben und deren Programmen.",
    ),
    ("Working", "Arbeitet"),
    ("Working for {}", "Arbeitet seit {}"),
    ("Waiting for your answer", "Wartet auf deine Antwort"),
    (
        "Waiting for your answer for {}",
        "Wartet seit {} auf deine Antwort",
    ),
    (
        "Turn finished, tasks run on",
        "Fertig, Aufgaben laufen weiter",
    ),
    (
        "Turn finished {} ago, tasks run on",
        "Vor {} fertig, Aufgaben laufen weiter",
    ),
    ("Idle for {}", "Ohne Auftrag seit {}"),
    ("The agent has ended", "Der Agent ist beendet"),
    ("No current task", "Keine laufende Aufgabe"),
    ("Latest statement", "Letzte Aussage"),
    ("Latest request", "Letzter Auftrag"),
    ("Tasks", "Aufgaben"),
    ("1 more task · {}", "1 weitere Aufgabe · {}"),
    ("{} more tasks · {}", "{} weitere Aufgaben · {}"),
    ("Show less", "Weniger anzeigen"),
    (
        "Show request, tasks and programs",
        "Auftrag, Aufgaben und Programme anzeigen",
    ),
    (
        "Runs in the background while the agent continues.",
        "Läuft im Hintergrund, während der Agent weiterarbeitet.",
    ),
    ("{} more programs · {}", "{} weitere Programme · {}"),
    ("Show fewer programs", "Weniger Programme anzeigen"),
    ("Helper programs of the agent", "Hilfsprogramme des Agenten"),
    (
        "Opens the details of the agent and all its programs",
        "Öffnet die Details des Agenten und aller seiner Programme",
    ),
    ("Works for", "Arbeitet für"),
    ("Show agent", "Agent anzeigen"),
    (
        "The Agents page is now in the navigation",
        "Die Seite „Agenten“ steht jetzt in der Navigation",
    ),
    (
        "Adds the Agents page: what the agents on this computer are working on, with their tests and builds. Reads the local session files of Claude Code and Codex. The texts stay on this computer and are not recorded.",
        "Ergänzt die Seite „Agenten“: woran die Agenten auf diesem Rechner arbeiten, mit ihren Tests und Builds. Liest die lokalen Sitzungsdateien von Claude Code und Codex. Die Texte bleiben auf diesem Rechner und werden nicht aufgezeichnet.",
    ),
];

/// Words in diagnostic measurements. The rest consists of numbers and units.
const GERMAN_FRAGMENTS: &[(&str, &str)] = &[
    (" of ", " von "),
    (" free", " frei"),
    ("pages/s in", "Seiten/s ein"),
    ("ms late", "ms zu spät"),
    ("at least ", "mindestens "),
    ("Commit ", "Commit "),
];

fn table() -> &'static HashMap<&'static str, &'static str> {
    static TABLE: OnceLock<HashMap<&'static str, &'static str>> = OnceLock::new();
    TABLE.get_or_init(|| GERMAN_TEXTS.iter().copied().collect())
}

fn settings_path() -> PathBuf {
    data_dir().join("language.txt")
}

pub fn is_german() -> bool {
    GERMAN.load(Ordering::Relaxed)
}

/// Format a number only. Never pass a name, path or command.
pub fn decimal(value: impl Into<f64>, places: usize) -> String {
    decimal_for(value.into(), places, is_german())
}

fn decimal_for(value: f64, places: usize, german: bool) -> String {
    let text = format!("{value:.places$}");
    if german { text.replace('.', ",") } else { text }
}

/// Diagnostic strings contain formatted numbers and sometimes program names. Localize only
/// standalone decimals followed by a known unit.
fn german_measurements(text: &str) -> String {
    const UNITS: &[&str] = &["GB", "MB", "KB", "TB", "B", "GHz", "ms", "%"];
    let bytes = text.as_bytes();
    let mut result = text.to_string().into_bytes();
    for (point, _) in text.match_indices('.') {
        let mut start = point;
        while start > 0 && bytes[start - 1].is_ascii_digit() {
            start -= 1;
        }
        let mut end = point + 1;
        while end < bytes.len() && bytes[end].is_ascii_digit() {
            end += 1;
        }
        if start == point || end == point + 1 {
            continue;
        }
        if start > 0 && bytes[start - 1] == b'-' {
            start -= 1;
        }
        if start > 0 && !bytes[start - 1].is_ascii_whitespace() {
            continue;
        }
        if !bytes.get(end).is_some_and(u8::is_ascii_whitespace) {
            continue;
        }
        let unit = text[end..].trim_start();
        if UNITS.iter().any(|known| {
            unit.strip_prefix(known).is_some_and(|rest| {
                rest.is_empty()
                    || rest.starts_with("/s")
                    || rest.starts_with(',')
                    || rest.starts_with(char::is_whitespace)
            })
        }) {
            result[point] = b',';
        }
    }
    // Replace only ASCII periods to preserve UTF-8.
    String::from_utf8(result).expect("replacing ASCII preserves UTF-8")
}

/// Set the session language and optionally remember it for next time.
pub fn set_german(german: bool, remember: bool) {
    GERMAN.store(german, Ordering::Relaxed);
    if remember {
        let _ = std::fs::write(settings_path(), if german { "de" } else { "en" });
    }
}

/// Load the saved language unless overridden by `--lang de` or `--lang en`. Default to English.
pub fn load() {
    let args: Vec<String> = std::env::args().collect();
    let from_args = args
        .iter()
        .position(|arg| arg == "--lang")
        .and_then(|position| args.get(position + 1))
        .cloned();
    let chosen = from_args.or_else(|| std::fs::read_to_string(settings_path()).ok());
    set_german(chosen.is_some_and(|text| text.trim() == "de"), false);
}

fn german(text: &str) -> &str {
    table().get(text).copied().unwrap_or(text)
}

fn fill(template: &str, values: &[&str]) -> String {
    let mut pieces = template.split("{}");
    let mut text = pieces.next().unwrap_or("").to_string();
    for (index, piece) in pieces.enumerate() {
        text.push_str(values.get(index).copied().unwrap_or(""));
        text.push_str(piece);
    }
    text
}

fn german_title(title: &str) -> String {
    if let Some(name) = title.strip_prefix("Not responding: ") {
        return format!("Reagiert nicht: {name}");
    }
    if let Some(drive) = title
        .strip_prefix("Disk ")
        .and_then(|rest| rest.strip_suffix(" overloaded"))
    {
        return format!("Laufwerk {drive} überlastet");
    }
    german(title).to_string()
}

fn german_value(value: &str) -> String {
    let mut text = german_measurements(value);
    for (english, german) in GERMAN_FRAGMENTS {
        text = text.replace(english, german);
    }
    text
}

/// Text in the current language.
pub fn t(text: &str) -> &str {
    if is_german() { german(text) } else { text }
}

/// Frequency in GHz. Zero indicates a missing reading and displays as a dash.
pub fn ghz(mhz: f32) -> String {
    if mhz > 0.0 {
        format!("{} GHz", decimal(mhz / 1000.0, 2))
    } else {
        "–".to_string()
    }
}

/// Fill `{}` placeholders in the same order in every language.
pub fn tf(template: &str, values: &[&str]) -> String {
    fill(t(template), values)
}

/// Localize a finding title, including compound titles.
pub fn finding_title(title: &str) -> String {
    if is_german() {
        german_title(title)
    } else {
        title.to_string()
    }
}

/// Localize decimal separators and explanatory words in a finding's measurement.
pub fn finding_value(step: &mon_diagnose::Step) -> String {
    if is_german() {
        german_step(step.role, &step.value)
    } else {
        step.value.clone()
    }
}

fn german_step(role: &str, value: &str) -> String {
    match role {
        "Foreground" | "Window" | "Waiting for" | "Most frequent" => value.to_string(),
        "Capture" => german(value).to_string(),
        // Preserve the name and translate only the measurement after it.
        "Top consumer" | "Most seen starts from" => value.rsplit_once(", ").map_or_else(
            || value.to_string(),
            |(name, measured)| format!("{name}, {}", german_value(measured)),
        ),
        _ => german_value(value),
    }
}

#[cfg(test)]
mod tests {
    use super::{GERMAN_TEXTS, fill, german, german_title, german_value, table};

    /// Update the key when an explanation changes or it will fall back to English.
    #[test]
    fn every_finding_explanation_has_a_german_text() {
        use mon_diagnose::Kind;
        for kind in [
            Kind::CpuSaturated,
            Kind::MemoryLow,
            Kind::CommitHigh,
            Kind::DiskBusy,
            Kind::KernelLoad,
            Kind::ProcessStorm,
            Kind::WindowHung,
            Kind::GpuFull,
            Kind::HeatCpu,
            Kind::HeatGpu,
            Kind::Throttled,
            Kind::EventsLost,
            Kind::Unknown,
        ] {
            let english = crate::overview::explain(kind);
            assert_ne!(german(english), english, "{kind:?}");
        }
    }

    #[test]
    fn placeholders_match_and_keys_are_unique() {
        assert_eq!(table().len(), GERMAN_TEXTS.len(), "doppelter Schlüssel");
        for (english, german) in GERMAN_TEXTS {
            assert_eq!(
                english.matches("{}").count(),
                german.matches("{}").count(),
                "{english}"
            );
        }
    }

    // Avoid changing the global language. Parallel tests also check English text.
    #[test]
    fn translates_known_text_and_keeps_the_rest() {
        assert_eq!(german("Overview"), "Übersicht");
        assert_eq!(german("firefox"), "firefox");
        assert_eq!(
            fill(german("{} of {} used, {} free"), &["1", "2", "3"]),
            "1 von 2 belegt, 3 frei"
        );
    }

    #[test]
    fn translates_composed_findings() {
        assert_eq!(german_title("Disk C overloaded"), "Laufwerk C überlastet");
        assert_eq!(german_title("Not responding: Code"), "Reagiert nicht: Code");
        assert_eq!(german_title("Memory low"), "Speicher knapp");
        assert_eq!(
            german_value("3.7 GB free, 6903 pages/s in"),
            "3,7 GB frei, 6903 Seiten/s ein"
        );
    }

    #[test]
    fn decimal_format_respects_language_without_changing_reports_or_identifiers() {
        assert_eq!(super::decimal_for(12.345, 2, true), "12,35");
        assert_eq!(super::decimal_for(12.345, 2, false), "12.35");
        assert_eq!(super::decimal_for(-0.25, 1, true), "-0,2");
        assert_eq!(super::decimal_for(98.0, 0, true), "98");
        assert_eq!(
            super::german_measurements("tool-v1.2.exe, 3.7 GB of 64.0 GB"),
            "tool-v1.2.exe, 3,7 GB of 64,0 GB"
        );
        for identifier in [
            "tool-v1.2.exe",
            "C:\\tools\\v1.2\\app.exe",
            "127.0.0.1:8080",
            "1.2 GB.exe",
        ] {
            assert_eq!(super::german_measurements(identifier), identifier);
        }
        assert_eq!(mon_diagnose::bytes_text(3.5 * 1024.0 * 1024.0), "3.5 MB");
        assert_eq!(super::german_step("Window", "Tool 1.2 GB"), "Tool 1.2 GB");
        assert_eq!(
            super::german_step("Top consumer", "Tool 1.2 GB, 3.7 GB"),
            "Tool 1.2 GB, 3,7 GB"
        );
        assert_eq!(
            super::german_step("Most seen starts from", "claude · tool of 1.2, 5 of 15"),
            "claude · tool of 1.2, 5 von 15"
        );
        assert_eq!(
            super::german_step("Process storm", "at least 150/s"),
            "mindestens 150/s"
        );
    }
}
