//! The spoken pools of `lines.ts`, copied by a script from the Node source (character for
//! character; change them in `lines.ts` first). Generated, don't edit by hand.

use super::{K, L, V};

/// 1. A planned night starts (after the jingle). Every line says {game}.
pub const START: &[&str] = &[
    "{game} tonight. Nobody bails. ‹Pažadėjot.›",
    "‹Žaidimų vakaras:› {game}. Let's go.",
    "{game}. ‹Pradedam.›",
    "[slow] In a world where nobody answered the poll, three heroes rose. {game}. This winter.",
    "[gemini: Say it like a deep, dramatic movie trailer narrator, full of gravel] Three legends. Zero preparation. {game}.",
    "[fast] And it's {game}! What a start! ‹Kokia pradžia!› The crowd goes absolutely mild!",
    "[gemini: Say it like a football commentator losing his mind after a last-minute goal, very fast and loud] Vithis to Koral, Koral to Ieva, Ieva logs in, {game}! Game night is ON!",
    "Attention please. Flight {game} is now boarding at gate three. ‖ ‹Keleiviai, prašome nesivėluoti.›",
    "‹Dėmesio.› This is the final call for {game}. Cats named Pūkis must stay at home.",
    "In two hundred metres, turn left into {game}. ‖ ‹Perskaičiuojamas maršrutas.›",
    "You have arrived at {game}. ‖ ‹Jūsų kelionės tikslas dešinėje.›",
    "[whisper] Breathe in. Breathe out. Feel the {game} flowing through you. ‹Ramiai.›",
    "[gemini: Say it like a calm meditation app voice, soothing, almost whispering] Close your eyes. Imagine no lag. Now open them. {game}.",
    "Quick sync before we start. Agenda item one: {game}. Agenda item two: also {game}. Any blockers? Great.",
    "Let's take this offline and circle back to {game}. ‖ ‹Šitas susitikimas galėjo būti laiškas.›",
    "Breaking news. Three adults in Lithuania have started {game}. More at eleven.",
    "‹Skubios žinios.› {game} has begun. ‖ Experts say nobody will sleep tonight.",
    "Hear ye, hear ye! By order of the Trio, {game} doth commence! ‹Tegyvuoja karalius!›",
    "[gemini: Say it like a pompous medieval herald with trumpets in his voice] Lords and ladies of the realm! {game} begins! Bring snacks, or be banished!",
    "Okay everyone, sit nicely! Today we are playing {game}! ‖ ‹Visi pasiruošę?› Wonderful!",
    "[gemini: Say it like a sweet, extremely patient kindergarten teacher] Inside voices, please. It's {game} time. Hands where I can see them.",
    "[fast] You're listening to Trio FM, number one for {game}! Up next: zero sleep!",
    "Good evening, night owls. Coming up after the break: {game}, and regret. ‖ Stay tuned.",
    "Your game night is important to us. Please hold. {game} will begin shortly. ‖ ‹Ačiū už kantrybę.›",
    "Thank you for calling {game} support. For Koral, press one. For snacks, press two.",
    "Tonight's forecast: heavy {game}, with a strong chance of nobody going to bed.",
    "[slow] Game. Night. Has. Begun. {game}. Beep.",
    "[whisper] Psst. It's {game}. ‖ Pass it on.",
    "[fast] {game} may cause sleep loss, rage and mild friendship. Terms and conditions apply.",
    "We are gathered here today ‖ to play {game}. ‖ ‹Amen.›",
    "Ladies and gentlemen, tonight's main event ‖ is {game}, ‖ ‹ir niekas nepabėgs.›",
    "[shout] {game}! ‹Visi į vietas!›",
    "‹Dėmesio, dėmesio!› {game}. ‖ ‹Telefonus padėti, užkandžius paruošti.›",
    "⟦de:Achtung! Der Spieleabend beginnt jetzt. Heute spielen wir⟧ {game}. ⟦de:Ordnung muss sein.⟧",
    "⟦es:¡Atención, amigos! Esta noche jugamos a⟧ {game}. ⟦es:¡Vamos!⟧",
    "⟦it:Mamma mia, che serata! Stasera si gioca a⟧ {game}. ⟦it:Andiamo!⟧",
    "⟦pl:Uwaga, uwaga! Dzisiaj gramy w⟧ {game}. ⟦pl:Do boju!⟧",
    "⟦ja:皆さん、こんばんは。今夜のゲームは⟧ {game} ⟦ja:です。頑張りましょう！⟧",
    "⟦fr:Mesdames et messieurs, ce soir c'est⟧ {game}. ‖ ⟦fr:Bonne chance, mes amis.⟧",
];

/// 2. A latecomer arrives in the night's room.
pub const LATE: &[&str] = &[
    "{who}, {mins} minutes late. We noticed.",
    "‹Labas,› {who}. Only {mins} minutes late. ‹Rekordas.›",
    "Look who it is. {who}. {mins} minutes, fashionably late.",
    "‹Pagaliau,› {who}. Now the party can actually start.",
    "Breaking news: {who} has arrived, {mins} minutes late. More at eleven.",
    "Attention please. Passenger {who}, you are {mins} minutes late. ‖ ‹Lėktuvas jau pakilo.›",
    "[whisper] {who} is here. Don't look. Just act normal.",
    "Recalculating. {who}, {mins} minutes behind schedule. ‖ ‹Perskaičiuojamas maršrutas.›",
    "⟦de:Pünktlichkeit ist eine Tugend,⟧ {who}. {mins} minutes late.",
    "Hear ye! {who} hath arrived, {mins} minutes tardy! ‖ ‹Gėda, gėda.›",
    "Your arrival is important to us, {who}. {mins} minutes late. ‖ ‹Ačiū, kad laukėte.›",
    "[fast] And {who} enters the pitch! {mins} minutes late, but who's counting? Everyone is counting.",
    "⟦it:Finalmente!⟧ {who}, {mins} minutes late. ⟦it:Mamma mia.⟧",
    "⟦ja:遅いですよ、⟧ {who}. {mins} minutes. ‖ ‹Labas vakaras.›",
];

/// Each person's own latecomer lines (in the Node object's order).
pub const LATE_PERSONAL: &[(&str, &[&str])] = &[
    (K, &[
        "{K}, {mins} minutes late. ‹Kaip visada, Venipak'o standartas.›",
        "{K}, ‹siunta pristatyta.› Signature not required.",
    ]),
    (V, &[
        "{V} finally deployed himself. {mins} minutes late. No rollback.",
        "{V} is here. The build only took {mins} minutes longer than promised.",
    ]),
    (L, &[
        "{L}, welcome. Pūkis let you go. ‹Ačiū, Pūki.›",
        "{L}, {mins} minutes late. ‹Vieną seriją, sakei.›",
        "{L}, {mins} minutes late. ‹Suprantam, nagai turėjo išdžiūti.›",
    ]),
];

/// 3. The Lobby question, aloud.
pub const LOBBY: &[&str] = &[
    "Playing something? ‹Ką žaidžiam?› Tap the game in game night.",
    "‹Labas.› What are we playing? The buttons are in game night.",
    "‹Nu, ką žaidžiam?› Pick it in the game night channel.",
    "Welcome to the Lobby. Please hold. The buttons are in game night. ‖ ‹Ačiū.›",
    "[whisper] What are we playing? Tap it in game night. Quietly.",
    "⟦de:Was spielen wir?⟧ ‖ The buttons are in game night.",
    "Two players detected. ‖ ‹Ką žaidžiam?› Pick it in game night.",
    "Attention, passengers in the Lobby. Please select your game in game night.",
];

/// 4. The lone early bird (the beep plays first, then one line).
pub const EARLY: &[&str] = &[
    "Beep beep. What are you waiting for, {who}? Chilling alone?",
    "‹Labas,› {who}. ‹Ko čia sėdi tamsoje?›",
    "{who}, it's not time yet. ‹Bet gerai, sėdėk.›",
    "{who}, early? ‹Gerai, aš irgi niekur neskubu.›",
    "Just checking you're alive, {who}. ‹Viskas gerai?›",
    "‹Tylu, ramu, jauku.› Peak gaming, {who}.",
    "Table for one? Right this way, {who}.",
    "‹Aš irgi čia vienas sėdžiu.› Want to be friends, {who}?",
    "[whisper] {who}... are you alone? ‖ ‹Labas.›",
    "⟦es:Hola,⟧ {who}. ⟦es:¿Estás solo?⟧ ‖ Waiting is a lifestyle.",
    "This is your captain speaking. {who}, we are early. Please remain seated.",
    "In two hundred metres, the others will arrive. Probably. ‖ Please wait, {who}.",
    "[slow] {who}. Breathe in. The others are coming. Breathe out. They are not.",
    "Your wait time is approximately: forever. ‖ ‹Ačiū už kantrybę,› {who}.",
];

/// Each person's own early-bird lines.
pub const EARLY_PERSONAL: &[(&str, &[&str])] = &[
    (K, &[
        "Beep beep, {K}. ‹Kurjeris atvyko anksčiau nei siunta.›",
        "{K}, early for once. ‹Pasižymėsiu kalendoriuje.›",
        "{K} delivered himself ahead of schedule. ‹Venipak'as niekada taip nedaro.›",
        "{K}, ‹ko lauki?› The others aren't even out for delivery yet.",
        "{K} is here, but nobody's home. ‹Paliksim prie durų.›",
        "{K}, here early. ‹Kurjeriai tave išmetė iš grupės?›",
    ]),
    (V, &[
        "Beep beep, {V}. Waiting for your own bot to start the night?",
        "{V}, ‹taip anksti? Vėl testuoji ant prodo?›",
        "{V} is here first. Of course. He built the waiting room.",
        "{V}, compiling friends. Please wait.",
        "‹Labas,› {V}. Even I'm not ready, and you wrote me.",
    ]),
    (L, &[
        "{L}, early? Pūkis must be asleep.",
        "{L}, here first. ‹Netflix'as palauks.›",
        "{L}, early? ‹Nagai jau išdžiūvo?›",
        "{L}, straight from the pole gym? ‹Bent kažkas čia sportuoja.›",
        "{L}, ‹ko čia viena sėdi?› The boys are still loading.",
    ]),
];

/// The English for each line with a span in another language (`tr(line, english)`), keyed by the raw line.
pub const TRANSLATIONS: &[(&str, &str)] = &[
    ("⟦de:Achtung! Der Spieleabend beginnt jetzt. Heute spielen wir⟧ {game}. ⟦de:Ordnung muss sein.⟧", "Attention! Game night starts now. Today we play {game}. There must be order."),
    ("⟦es:¡Atención, amigos! Esta noche jugamos a⟧ {game}. ⟦es:¡Vamos!⟧", "Attention, friends! Tonight we play {game}. Let's go!"),
    ("⟦it:Mamma mia, che serata! Stasera si gioca a⟧ {game}. ⟦it:Andiamo!⟧", "Mamma mia, what an evening! Tonight we play {game}. Let's go!"),
    ("⟦pl:Uwaga, uwaga! Dzisiaj gramy w⟧ {game}. ⟦pl:Do boju!⟧", "Attention, attention! Today we play {game}. Into battle!"),
    ("⟦ja:皆さん、こんばんは。今夜のゲームは⟧ {game} ⟦ja:です。頑張りましょう！⟧", "Good evening, everyone. Tonight's game is {game}. Let's do our best!"),
    ("⟦fr:Mesdames et messieurs, ce soir c'est⟧ {game}. ‖ ⟦fr:Bonne chance, mes amis.⟧", "Ladies and gentlemen, tonight it's {game}. Good luck, my friends."),
    ("⟦de:Pünktlichkeit ist eine Tugend,⟧ {who}. {mins} minutes late.", "Punctuality is a virtue, {who}. {mins} minutes late."),
    ("⟦it:Finalmente!⟧ {who}, {mins} minutes late. ⟦it:Mamma mia.⟧", "Finally! {who}, {mins} minutes late. Mamma mia."),
    ("⟦ja:遅いですよ、⟧ {who}. {mins} minutes. ‖ ‹Labas vakaras.›", "You're late, {who}. {mins} minutes. Good evening."),
    ("⟦de:Was spielen wir?⟧ ‖ The buttons are in game night.", "What are we playing? The buttons are in game night."),
    ("⟦es:Hola,⟧ {who}. ⟦es:¿Estás solo?⟧ ‖ Waiting is a lifestyle.", "Hello, {who}. Are you alone? Waiting is a lifestyle."),
];
