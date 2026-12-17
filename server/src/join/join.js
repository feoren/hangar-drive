"use strict";
// The invite page in the browser's language. The invite stays in the fragment: this script only
// reads it here to build the app's link and never sends it anywhere.
const TEXTS = {
  de: {
    title: "Deine Einladung zu Hangar Drive",
    body: "Hangar Drive ist eine App für deinen Computer. Zwei Schritte, dann geht es los.",
    install: "Hangar Drive herunterladen und installieren",
    download: "Herunterladen",
    use: "Einladung in der App öffnen",
    open: "In Hangar Drive öffnen",
    fallback: "Öffnet sich nichts? Kopiere den Link, starte Hangar Drive und füge ihn dort ein.",
    copy: "Link kopieren",
    copied: "Kopiert",
    missing: "In diesem Link fehlt die Einladung. Kopiere ihn noch einmal ganz.",
  },
  el: {
    title: "Η πρόσκλησή σου στο Hangar Drive",
    body: "Το Hangar Drive είναι μια εφαρμογή για τον υπολογιστή σου. Δύο βήματα και ξεκινάς.",
    install: "Κατέβασε και εγκατέστησε το Hangar Drive",
    download: "Λήψη",
    use: "Άνοιξε την πρόσκληση στην εφαρμογή",
    open: "Άνοιγμα στο Hangar Drive",
    fallback:
      "Δεν ανοίγει τίποτα; Αντίγραψε τον σύνδεσμο, ξεκίνα το Hangar Drive και επικόλλησέ τον εκεί.",
    copy: "Αντιγραφή συνδέσμου",
    copied: "Αντιγράφηκε",
    missing: "Από αυτόν τον σύνδεσμο λείπει η πρόσκληση. Αντίγραψέ τον ξανά ολόκληρο.",
  },
  es: {
    title: "Tu invitación a Hangar Drive",
    body: "Hangar Drive es una aplicación para tu ordenador. Dos pasos y listo.",
    install: "Descarga e instala Hangar Drive",
    download: "Descargar",
    use: "Abre la invitación en la aplicación",
    open: "Abrir en Hangar Drive",
    fallback: "¿No se abre nada? Copia el enlace, inicia Hangar Drive y pégalo allí.",
    copy: "Copiar enlace",
    copied: "Copiado",
    missing: "A este enlace le falta la invitación. Cópialo de nuevo entero.",
  },
  fr: {
    title: "Ton invitation à Hangar Drive",
    body: "Hangar Drive est une application pour ton ordinateur. Deux étapes et c’est parti.",
    install: "Télécharge et installe Hangar Drive",
    download: "Télécharger",
    use: "Ouvre l’invitation dans l’application",
    open: "Ouvrir dans Hangar Drive",
    fallback: "Rien ne s’ouvre ? Copie le lien, lance Hangar Drive et colle-le dedans.",
    copy: "Copier le lien",
    copied: "Copié",
    missing: "Il manque l’invitation dans ce lien. Copie-le de nouveau en entier.",
  },
  it: {
    title: "Il tuo invito a Hangar Drive",
    body: "Hangar Drive è un’app per il tuo computer. Due passaggi e sei pronto.",
    install: "Scarica e installa Hangar Drive",
    download: "Scarica",
    use: "Apri l’invito nell’app",
    open: "Apri in Hangar Drive",
    fallback: "Non si apre nulla? Copia il link, avvia Hangar Drive e incollalo lì.",
    copy: "Copia link",
    copied: "Copiato",
    missing: "In questo link manca l’invito. Copialo di nuovo per intero.",
  },
  ja: {
    title: "Hangar Drive への招待",
    body: "Hangar Drive はパソコン用のアプリです。2 つの手順で始められます。",
    install: "Hangar Drive をダウンロードしてインストール",
    download: "ダウンロード",
    use: "アプリで招待を開く",
    open: "Hangar Drive で開く",
    fallback:
      "何も開かない場合は、リンクをコピーして Hangar Drive を起動し、そこに貼り付けてください。",
    copy: "リンクをコピー",
    copied: "コピーしました",
    missing: "このリンクには招待が含まれていません。もう一度全体をコピーしてください。",
  },
  pl: {
    title: "Twoje zaproszenie do Hangar Drive",
    body: "Hangar Drive to aplikacja na komputer. Dwa kroki i gotowe.",
    install: "Pobierz i zainstaluj Hangar Drive",
    download: "Pobierz",
    use: "Otwórz zaproszenie w aplikacji",
    open: "Otwórz w Hangar Drive",
    fallback: "Nic się nie otwiera? Skopiuj link, uruchom Hangar Drive i wklej go tam.",
    copy: "Kopiuj link",
    copied: "Skopiowano",
    missing: "W tym linku brakuje zaproszenia. Skopiuj go jeszcze raz w całości.",
  },
  pt: {
    title: "Seu convite para o Hangar Drive",
    body: "O Hangar Drive é um aplicativo para o seu computador. Dois passos e pronto.",
    install: "Baixe e instale o Hangar Drive",
    download: "Baixar",
    use: "Abra o convite no aplicativo",
    open: "Abrir no Hangar Drive",
    fallback: "Nada abriu? Copie o link, inicie o Hangar Drive e cole o link lá.",
    copy: "Copiar link",
    copied: "Copiado",
    missing: "Falta o convite neste link. Copie o link inteiro de novo.",
  },
  ru: {
    title: "Твоё приглашение в Hangar Drive",
    body: "Hangar Drive работает как приложение на твоём компьютере. Два шага, и всё готово.",
    install: "Скачай и установи Hangar Drive",
    download: "Скачать",
    use: "Открой приглашение в приложении",
    open: "Открыть в Hangar Drive",
    fallback: "Ничего не открылось? Скопируй ссылку, запусти Hangar Drive и вставь её там.",
    copy: "Скопировать ссылку",
    copied: "Скопировано",
    missing: "В этой ссылке нет приглашения. Скопируй её ещё раз целиком.",
  },
  tr: {
    title: "Hangar Drive davetin",
    body: "Hangar Drive bilgisayarın için bir uygulamadır. İki adımda hazırsın.",
    install: "Hangar Drive’ı indir ve kur",
    download: "İndir",
    use: "Daveti uygulamada aç",
    open: "Hangar Drive’da aç",
    fallback:
      "Hiçbir şey açılmadı mı? Bağlantıyı kopyala, Hangar Drive’ı başlat ve oraya yapıştır.",
    copy: "Bağlantıyı kopyala",
    copied: "Kopyalandı",
    missing: "Bu bağlantıda davet eksik. Tamamını yeniden kopyala.",
  },
  zh: {
    title: "你的 Hangar Drive 邀请",
    body: "Hangar Drive 是一款电脑应用。只需两步即可开始。",
    install: "下载并安装 Hangar Drive",
    download: "下载",
    use: "在应用中打开邀请",
    open: "在 Hangar Drive 中打开",
    fallback: "没有反应？请复制链接，启动 Hangar Drive，然后粘贴到那里。",
    copy: "复制链接",
    copied: "已复制",
    missing: "此链接中缺少邀请。请重新复制完整链接。",
  },
};

document.addEventListener("DOMContentLoaded", () => {
  const byId = (id) => document.getElementById(id);
  const language = (navigator.languages || [navigator.language])
    .map((tag) => String(tag).slice(0, 2).toLowerCase())
    .find((tag) => tag === "en" || Object.hasOwn(TEXTS, tag));
  const texts = Object.hasOwn(TEXTS, language || "") ? TEXTS[language] : null;
  if (texts) {
    document.documentElement.lang = language;
    for (const node of document.querySelectorAll("[data-text]")) {
      node.textContent = texts[node.dataset.text];
    }
    document.title = texts.title;
  }
  // <token>[.<server ID>[.<pin>]]: base64url, hex and dots only, a few hundred characters.
  const fragment = location.hash.slice(1);
  if (!/^[A-Za-z0-9_-]{22}(\.[0-9a-f]{32}(\.[A-Za-z0-9_-]{43})?)?$/.test(fragment)) {
    byId("missing").hidden = false;
    return;
  }
  const base = location.origin + location.pathname.replace(/\/join\/?$/, "/");
  byId("open").href = "hangar-drive://join#" + fragment + "@" + base;
  byId("steps").hidden = false;
  const copy = byId("copy");
  if (!navigator.clipboard) return;
  copy.hidden = false;
  copy.addEventListener("click", () => {
    navigator.clipboard.writeText(location.href).then(
      () => {
        copy.textContent = texts ? texts.copied : "Copied";
      },
      () => {
        copy.hidden = true;
      },
    );
  });
});
