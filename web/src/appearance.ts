(() => {
  // Start one request while parsing. WebKit can fetch a no-store preload twice.
  // About uses this same script but does not consume any collection data.
  if(document.currentScript?.hasAttribute('data-dashboard')) {
    window.dashboardManifest=fetch('/data/manifest.json',{cache:'no-store'}).catch(()=>null);
  }
  const root=document.documentElement;
  let savedTheme: string | null=null, savedLanguage: string | null=null;
  try {
    savedTheme=localStorage.getItem('orphanwiki-theme');
    savedLanguage=localStorage.getItem('orphanwiki-language');
  } catch { /* The system theme and English still work without storage. */ }
  const dark=savedTheme==='dark'||(savedTheme!=='light'&&window.matchMedia?.('(prefers-color-scheme: dark)').matches);
  root.dataset.theme=dark?'dark':'light';

  const italian=savedLanguage==='it';
  if(italian) {
    root.lang='it';
    root.dataset.languagePending='';
  }
  // The parser has finished when the document becomes interactive, even if the app module is still loading.
  document.addEventListener('readystatechange',()=>{
    if(italian) {
      for(const node of document.querySelectorAll<HTMLElement>('[data-i18n]'))node.textContent=node.dataset.i18n!;
      for(const attr of ['placeholder','aria-label','title']) {
        for(const node of document.querySelectorAll(`[data-i18n-${attr}]`))node.setAttribute(attr,node.getAttribute(`data-i18n-${attr}`)!);
      }
      const languageButton=document.getElementById('ui-language-toggle');
      if(languageButton) {
        languageButton.textContent='IT';
        languageButton.setAttribute('aria-label','Interfaccia italiana: passa all’inglese');
      }
    }
    const themeButton=document.getElementById('theme-toggle');
    if(dark)themeButton?.setAttribute('aria-label',italian?'Modalità scura: passa alla modalità chiara':'Dark mode: switch to light mode');
    else if(italian)themeButton?.setAttribute('aria-label','Modalità chiara: passa alla modalità scura');
    delete root.dataset.languagePending;
  },{once:true});
})();
