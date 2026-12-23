import {createExplorer, DEFAULT_CARD_ORDER, readVoteReceipt, submitCardVote} from './explorer.js';
import type {VoteReceipt} from './explorer.js';
import {wikimediaAPI} from './wikimedia.js';
import {configureProfile,clearProfileCache,recentWikipediaEdits,readProfileTopics} from './profile.js';
import {configureEditorial, resetReviews, setConnectionCopyRequest, wikiLink, candidateReasons, cardTitle, candidateOrder, referenceCount, reviewedEdge, closedEdge, reviewedOnly, reviewBadge, loadSharedReviews, closeReview, activePromptReview, showReview, fixRequest, updatePreparedPrompt, closePrompt, copyPrompt, connectionCopyRequest, copyConnectionPrompt, fixLink, submitProposals} from './editorial.js';
import {createCharts} from './charts.js';
import type {PageObservation, Candidate, CandidateRecord, Dataset, ManifestEntry, Provider, CreatorRow, DashboardModule, DashboardSummaryData, RecentEdit, InterestReport} from './types.js';
import {ARTICLE_INDEX_FIELDS} from './types.js';
import {$, element, creatorsPage, connectionsPage, deorphanizePage} from './dom.js';
import {t, number, readPreference, savePreference, uiLanguage, setUILanguage, editionName} from './i18n.js';
import {validateDataset, readConnections, readSummary, validateManifest, canonicalJSON} from './datasets.js';
import {isRecord,validEditorialRanking} from './validation.js';
import {calculateReport, setCalculator} from './reports.js';

declare global {
  interface Window { dashboardManifest?: Promise<Response | null>; }
}
declare const nativeModuleUrl: string;
declare const topicLabels: readonly string[];
let publication='';
let curvesLoading=false;
const [,,routeLanguage,routePageID]=window.location.pathname.split('/');
const datasetSection=deorphanizePage?'deorphanize':creatorsPage?'creators':'articles';
let selectedLanguage='';
let refreshLanguagePicker: (()=>void) | undefined;
const llmProviders: Record<string, Provider> = {
  chatgpt:{name:'ChatGPT',url:'https://chatgpt.com/'},
  gemini:{name:'Gemini',url:'https://gemini.google.com/'},
  claude:{name:'Claude',url:'https://claude.ai/'},
  qwen:{name:'Qwen',url:'https://chat.qwen.ai/'},
  kimi:{name:'Kimi',url:'https://www.kimi.ai/'},
  glm:{name:'GLM',url:'https://chat.z.ai/'},
  mistral:{name:'Mistral',url:'https://chat.mistral.ai/chat'},
  other:{name:'Altro',url:null}
};
const liftWingKey='lift-wing',manualProviderKeys=Object.keys(llmProviders);
let llmProvider=readPreference('orphanwiki-llm','qwen',manualProviderKeys);
const llmPreference=()=>llmProviders[liftWingKey]?'orphanwiki-deorphanize-llm':'orphanwiki-llm';
let theme=readPreference('orphanwiki-theme','system',['system','light','dark']);
const systemTheme=window.matchMedia?.('(prefers-color-scheme: dark)');
function applyTheme() {
  const active=theme==='system'?(systemTheme?.matches?'dark':'light'):theme;
  document.documentElement.dataset.theme=active;
  const description=t(active==='light'?'Modalità chiara: passa alla modalità scura':'Modalità scura: passa alla modalità chiara');
  $('theme-toggle')!.setAttribute('aria-label',description);
  $('theme-toggle')!.title=description;
}
function applyTranslations() {
  document.documentElement.lang=uiLanguage;
  const languageButton=$('ui-language-toggle')!;
  languageButton.textContent=uiLanguage.toUpperCase();
  const description=t(uiLanguage==='it'?'Interfaccia italiana: passa all’inglese':'Interfaccia inglese: passa all’italiano');
  languageButton.setAttribute('aria-label',description);languageButton.title=description;
  applyTheme();
  for(const node of document.querySelectorAll<HTMLElement>('[data-i18n]'))node.textContent=t(node.dataset.i18n!);
  for(const attr of ['placeholder','aria-label','title'])for(const node of document.querySelectorAll(`[data-i18n-${attr}]`))node.setAttribute(attr,t(node.getAttribute('data-i18n-'+attr)!));
  refreshLanguagePicker?.();
  if(deorphanizePage&&datasetEntries.length&&!selectedLanguage)$('status')!.textContent=t('Seleziona una lingua per visualizzare le voci orfane.');
  setVoteNotice(voteNotice);
}

const pageLanguage = (row: PageObservation) => row.language || data.metadata.language;
const pageKey = (row: PageObservation) => data.metadata.kind==='aggregate'?`${pageLanguage(row)}:${row.page_id}`:String(row.page_id);
const creatorMode = (): 'observed' | 'history' | 'missing' =>
  ['collected','partially_collected'].includes(data.metadata.creators?.status??'')?'observed':
  ['collected','partially_collected'].includes(data.metadata.history?.status??'')?'history':'missing';
const creatorsAvailable = () => creatorMode()!=='missing';
const label = (row: PageObservation) => (data.metadata.kind==='aggregate'?pageLanguage(row).toUpperCase()+' · ':'')+(row.category ?? t('Senza categoria idonea'));
let data: Dataset, datasetFile: string, loadVersion = 0, connectionOffset = 0, creatorRows: CreatorRow[] = [];
const connectionPageSize=16;
let connectionReviewed = false;
let datasetController = new AbortController();
let precomputed: DashboardSummaryData;
let profileRequestVersion = 0;
let profileController = new AbortController();
let profileContributions: RecentEdit[] | null = null;
let cardRequestVersion=0,cardController=new AbortController(),cardHydration: Promise<void>=Promise.resolve();
let activeCardFetches=0;
const waitingCardFetches: (()=>void)[]=[];

let authEnabled: boolean | null=null,authUsername: string | null=null;
let authError: string | null=null,authBusy=false;
const targetFilterIds=['candidate-show-disambiguation','candidate-show-redirects','candidate-show-without-connections',
  'candidate-show-names','candidate-show-indexes','candidate-show-maintenance'] as const;
interface GuestVote {
  dataset: string;
  title: string;
  receipt: VoteReceipt;
  positive: boolean;
  view: {order: string; search: string; category: string; offset: number; filters: boolean[]};
}
let guestRating: {vote: GuestVote | null; opener: HTMLButtonElement; reset: () => void} | null=null;
let voteNotice='';
const guestVoteStorage='orphanwiki-pending-vote';
const voteReturnParameter='vote-return';
function setVoteNotice(message: string) {
  voteNotice=message;
  const notice=$('candidate-vote-notice');
  if(notice)notice.textContent=t(message);
}
function voteError(error: unknown): string {
  return error instanceof Error&&error.message==='Accedi con Wikimedia per votare.'
    ?error.message:'Impossibile salvare il voto. Riprova.';
}
function takeGuestVote(): GuestVote | null {
  const url=new URL(window.location.href),marker=url.searchParams.get(voteReturnParameter);
  if(marker!==null) {
    url.searchParams.delete(voteReturnParameter);
    window.history.replaceState(window.history.state,'',url);
  }
  try {
    const stored=sessionStorage.getItem(guestVoteStorage);
    sessionStorage.removeItem(guestVoteStorage);
    if(!marker||!stored)return null;
    const draft: unknown=JSON.parse(stored);
    const view=isRecord(draft)?draft.view:null;
    if(!isRecord(draft)||draft.marker!==marker||typeof draft.expires!=='number'||draft.expires<Date.now()||
      typeof draft.dataset!=='string'||
      typeof draft.title!=='string'||typeof draft.positive!=='boolean'||!isRecord(view)||
      typeof view.order!=='string'||typeof view.search!=='string'||typeof view.category!=='string'||
      typeof view.offset!=='number'||!Array.isArray(view.filters)||view.filters.length!==targetFilterIds.length)return null;
    const receipt=readVoteReceipt(draft.receipt);
    const filters=view.filters.map((value: unknown)=>value===true);
    return receipt?{dataset:draft.dataset,title:draft.title,positive:draft.positive,receipt,
      view:{order:view.order,search:view.search,category:view.category,offset:view.offset,filters}}:null;
  } catch {return null;}
}
async function finishGuestVote(vote: GuestVote) {
  try {
    await submitCardVote(vote.receipt,vote.positive);
    setVoteNotice('Voto salvato.');
  } catch(error) {setVoteNotice(voteError(error));}
}
function showVoteLogin(vote: GuestVote | null,opener: HTMLButtonElement,reset: () => void) {
  guestRating={vote,opener,reset};
  $('vote-login-status')!.textContent=t(authEnabled!==true?'Accesso Wikimedia non disponibile al momento. Riprova.':
    !vote?'Votazione non disponibile.':'');
  renderAuth();
  $('vote-login-dialog')!.showModal();
}
function closeVoteLogin() {
  const active=guestRating;
  guestRating=null;
  $('vote-login-dialog')?.close();
  if(!active)return;
  active.reset();
  if(active.opener.isConnected)active.opener.focus();
  try {sessionStorage.removeItem(guestVoteStorage);} catch { /* Storage is optional until login. */ }
}
const validUsername=(value: unknown): value is string=>typeof value==='string'&&value.length>0&&value.length<=255&&!/[\u0000-\u001f\u007f#<>|\[\]{}]/.test(value);
function userPage(username: string, language: string): string {
  const edition=/^[a-z][a-z0-9-]{0,19}$/.test(language)&&language!=='all'?language:uiLanguage;
  return `https://${edition}.wikipedia.org/wiki/User:${encodeURIComponent(username.replaceAll(' ','_'))}`;
}
function renderAuth() {
  $('auth-login')!.hidden=authUsername!==null;
  $('auth-login')!.disabled=authBusy;
  $('auth-login')!.setAttribute('aria-busy',String(authBusy));
  $('auth-toggle')!.setAttribute('aria-label',t('Account Wikimedia')+(authUsername?' · '+authUsername:''));
  const user=$('auth-user')!;user.hidden=authUsername===null;user.textContent=authUsername??'';
  if(authUsername)user.href=userPage(authUsername,data?.metadata.language??uiLanguage);
  $('auth-logout')!.hidden=authUsername===null;
  const message=authError??(authEnabled!==true?'Accesso Wikimedia non disponibile al momento. Riprova.':'');
  $('auth-status')!.textContent=t(message);$('auth-status')!.hidden=!message;
  const voteLogin=$('vote-login');
  if(voteLogin)voteLogin.disabled=authBusy||authEnabled!==true||!guestRating?.vote;
  if($('profile-username')) { $('profile-username')!.disabled=authUsername!==null;if(authUsername)$('profile-username')!.value=authUsername; }
}
function clearProfile() {
  ++profileRequestVersion;profileController.abort();profileController=new AbortController();
  profileContributions=null;clearProfileCache();
  if($('profile-username'))$('profile-username')!.value='';
  if($('profile-status'))$('profile-status')!.textContent='';
  if($('profile-sort-option'))$('profile-sort-option')!.disabled=true;
  if($('profile-apply'))$('profile-apply')!.disabled=false;
  if($('candidate-sort')?.value==='personalized')$('candidate-sort')!.value=DEFAULT_CARD_ORDER;
}
async function authRequest(action: 'session' | 'logout'): Promise<void> {
  const controller=new AbortController(),timer=setTimeout(()=>controller.abort(),8000);
  try {
    const response=await fetch('/api/auth/'+action,{cache:'no-store',credentials:'same-origin',signal:controller.signal,
      ...(action==='logout'?{method:'POST',headers:{'Content-Type':'application/json'},body:'{}'}:{})});
    if(!response.ok)throw new Error('Accesso Wikipedia non disponibile');
    const payload: unknown=await response.json();
    if(!isRecord(payload)||typeof payload.enabled!=='boolean'||!(payload.username===null||validUsername(payload.username))||!payload.enabled&&payload.username!==null)throw new Error('Accesso Wikipedia non disponibile');
    if(authUsername!==payload.username)clearProfile();
    authEnabled=payload.enabled;authUsername=payload.username;authError=null;
    if(deorphanizePage&&action==='session') {
      const mode=payload.proposals==='live'||payload.proposals==='preview'?payload.proposals:undefined;
      if(mode!==llmProviders[liftWingKey]?.proposals) {
        if(mode)llmProviders[liftWingKey]={name:'QWEN (LiftWing)',url:null,proposals:mode};
        else delete llmProviders[liftWingKey];
        llmProvider=readPreference(llmPreference(),mode?liftWingKey:'qwen',Object.keys(llmProviders));
        populateLlmProviders();
      }
    }
  } finally {clearTimeout(timer);}
  renderAuth();
}
async function loadAuth() {await authRequest('session');}
async function login(draft?: GuestVote) {
  if(authBusy)return;
  authBusy=true;authError=null;renderAuth();
  try {
    await authRequest('session');
    if(draft&&guestRating?.vote!==draft)return;
    if(authEnabled!==true)throw new Error('Accesso non disponibile');
    if(authUsername) {
      if(draft) {
        await finishGuestVote(draft);
        closeVoteLogin();
        if(data)renderDataset();
      }
      return;
    }
    let returnTo=window.location.pathname.slice(1)||'articles';
    if(draft) {
      const marker=crypto.randomUUID();
      sessionStorage.setItem(guestVoteStorage,JSON.stringify({...draft,marker,expires:Date.now()+15*60*1000}));
      returnTo+='?'+new URLSearchParams({[voteReturnParameter]:marker}).toString();
    }
    window.location.assign('/api/auth/login?return_to='+encodeURIComponent(returnTo));
  } catch {
    authError='Accesso Wikimedia non disponibile al momento. Riprova.';
    if(draft&&guestRating?.vote===draft)$('vote-login-status')!.textContent=t(authError);
  }
  finally {authBusy=false;renderAuth();}
}
async function logout() {
  $('auth-logout')!.disabled=true;
  try {await authRequest('logout');closePrompt();if(data)renderDataset();}
  catch {authError='Accesso Wikimedia non disponibile al momento. Riprova.';renderAuth();}
  finally {$('auth-logout')!.disabled=false;}
}

async function observedTopics(edits: RecentEdit[], version: number): Promise<RecentEdit[] | null> {
  if(version!==profileRequestVersion||!data)return null;
  const enriched=edits.map(edit=>({...edit,topic_labels:null as string[] | null}));
  const groups=new Map<string,RecentEdit[]>();
  for(const edit of enriched)if(edit.namespace===0&&edit.page_id>0) {
    const group=groups.get(edit.language)??[];group.push(edit);groups.set(edit.language,group);
  }
  const signal=profileController.signal;
  let active=0;
  const waiting: (() => void)[]=[];
  // Share four download/JSON slots across all languages and their shard workers.
  async function schedule(operation: () => Promise<unknown>): Promise<unknown> {
    if(active>=4)await new Promise<void>(resolve=>waiting.push(resolve));else active++;
    try {signal.throwIfAborted();return await operation();}
    finally {const next=waiting.shift();if(next)next();else active--;}
  }
  const jobs: {entry: ManifestEntry; edits: RecentEdit[]}[]=[];
  for(const [language,edits] of groups) {
    // The manifest is sorted newest first, independently of displayed cards.
    const entry=datasetEntries.find(item=>item.language===language&&item.kind!=='aggregate');
    if(!entry?.profile_topics_dir)throw new Error('Trasporto osservazioni non disponibile');
    jobs.push({entry,edits});
  }
  async function observe(job: typeof jobs[number]) {
    signal.throwIfAborted();
    const found=await readProfileTopics(job.entry,new Set(job.edits.map(edit=>edit.page_id)),signal,schedule);
    if(version!==profileRequestVersion)return;
    for(const edit of job.edits)edit.topic_labels=found.get(edit.page_id)??null;
  }
  let next=0;
  async function worker() {
    while(next<jobs.length)await observe(jobs[next++]);
  }
  try {
    await Promise.all(Array.from({length:Math.min(4,jobs.length)},()=>worker()));
  } catch(error) {
    if(version===profileRequestVersion)profileController.abort();
    throw error;
  }
  if(version!==profileRequestVersion)return null;
  return enriched;
}
async function scoreProfile(edits: RecentEdit[], version: number) {
  $('profile-status')!.textContent=t('Caricamento dei temi delle pagine modificate…');
  const enriched=await observedTopics(edits,version);
  if(version!==profileRequestVersion||!enriched||!data)return;
  if(!enriched.some(edit=>edit.topic_labels?.length))throw new Error('Nessuna delle ultime 100 modifiche nelle Wikipedie analizzate ha temi utilizzabili nelle ultime raccolte disponibili.');
  const bindings: DashboardModule=await import(nativeModuleUrl);
  await bindings.default();
  if(version!==profileRequestVersion)return;
  setCalculator(bindings.calculate);
  const report=calculateReport<InterestReport>('interests',{edits:enriched,candidates:[],aggregate:data.metadata.kind==='aggregate'});
  explorer.setProfileEdits(enriched);
  $('profile-sort-option')!.disabled=false;
  $('candidate-sort')!.value='personalized';candidateCards();
  const languages=[...new Set(enriched.filter(edit=>edit.topic_labels?.length).map(edit=>edit.language))].sort();
  $('profile-status')!.textContent=t('Profilo: {edits} modifiche nelle Wikipedie analizzate; temi utilizzabili per {known}, nelle lingue {languages}. Le altre modifiche restano senza temi utilizzabili. Fonti: ultime raccolte disponibili per lingua.',
    {edits:number(report.total_edits),known:number(report.known_topic_edits),languages:languages.map(language=>language.toUpperCase()).join(', ')});
}
async function applyProfile() {
  if(deorphanizePage&&(!selectedLanguage||document.body.dataset.loading==='true'))return;
  const version=++profileRequestVersion;
  profileController.abort();profileController=new AbortController();
  const button=$('profile-apply')!;button.disabled=true;
  $('profile-sort-option')!.disabled=true;
  if($('candidate-sort')!.value==='personalized')$('candidate-sort')!.value=DEFAULT_CARD_ORDER;
  $('profile-status')!.textContent=t('Caricamento delle ultime 100 modifiche nelle Wikipedie analizzate…');
  try {
    const edits=await recentWikipediaEdits(authUsername??$('profile-username')!.value.trim(),profileController.signal,
      message=>{if(version===profileRequestVersion)$('profile-status')!.textContent=message;});
    if(version!==profileRequestVersion)return;
    profileContributions=edits;
    if(!edits.length)throw new Error('L’utente non ha modifiche pubbliche nelle Wikipedie analizzate collegate');
    await scoreProfile(edits,version);
  } catch(error) {
    if(version===profileRequestVersion) {
      profileContributions=null;$('profile-sort-option')!.disabled=true;
      throw error;
    }
  } finally {if(version===profileRequestVersion)button.disabled=false;}
}
// Taxonomy labels are supplied by the same Rust configuration as inference.
let topicTaxonomy: Record<string, string[]> = {};
let topicDisplayNames = new Map<string,string>();
const {paperProfiles, categories, distribution, creatorCharts, historyCharts}=createCharts({
  get data(){return data;}, get precomputed(){return precomputed;},
  get topicDisplayNames(){return topicDisplayNames;}, creatorMode
});
function articleLabels(page: PageObservation): string[] {
  const mode=$('article-classification')?.value||'categories';
  if(mode==='categories')return [label(page)];
  if(page.topic_status!=='predicted'||!Array.isArray(page.topic_labels))return [t('Temi non disponibili')];
  const names=mode==='macro'?Object.keys(topicTaxonomy).filter(parent=>page.topic_labels!.some(topic=>topic.startsWith(parent+'.'))):
    page.topic_labels.map(topic=>topicDisplayNames.get(topic)).filter((name): name is string=>typeof name==='string').sort();
  return names.length?names:[t('Nessun tema sopra soglia')];
}
function articleList() {
  if(!$('article-rows')!||document.getElementById('article-explorer')?.hidden)return;
  if(databaseList('articles',articleList))return;
  const visible=data.pages;
  const box=$('article-rows')!;box.replaceChildren();
  for(const page of visible) {
    const row=element('tr'),title=element('td');title.append(wikiLink(page.title,pageLanguage(page)));
    row.append(title,...[articleLabels(page).join(' · '),page.orphan?t('Sì'):t('No'),number(page.length_bytes),page.created_at?new Date(page.created_at).toISOString().slice(0,10):'—',number(page.in_degree),number(data.link_candidates?.[pageKey(page)]?.candidate_count)].map(value=>element('td',value)));
    box.append(row);
  }
  $('article-info')!.textContent=t('{n} voci · {shown} visualizzate',{n:number(data.pages.length),shown:number(visible.length)});
}
function creatorListInfo(total: number,shown: number): string {
  return creatorsAvailable()?t(creatorMode()==='history'?
    '{n} creatori ricostruiti · {shown} visualizzati. ID storici locali; attribuzione dalla prima revisione osservata. Tipo account alla data del dump; conteggi limitati alle voci attribuite nel censimento.':
    '{n} creatori · {shown} visualizzati. Identificativi locali; lingue limitate alle wiki esaminate.',
    {n:number(total),shown:number(shown)}):t('Dati sui creatori non disponibili per questa raccolta.');
}
function creatorList() {
  if(!$('creator-rows')!||document.getElementById('creator-explorer')?.hidden)return;
  if(databaseList('creators',creatorList))return;
  const articlesHeading=document.getElementById('creator-articles-heading');
  if(articlesHeading)articlesHeading.hidden=creatorMode()==='history';
  const visible=creatorRows;
  const box=$('creator-rows')!;box.replaceChildren();
  const types: Record<string, string> = {registered:'Registrato',bot:'Bot',temporary:'Temporaneo',no_bot_flag:'Senza flag bot'};
  for(const creator of visible) {
    const row=element('tr');
    row.append(...[creator.key,t(types[creator.type ?? '']||'—'),...(creatorMode()==='history'?[]:[number(creator.articles)]),number(creator.total),number(creator.orphans),number(creator.percent)+'%',[...creator.languages].sort().join(', ').toUpperCase()||'—'].map(value=>element('td',value)));
    box.append(row);
  }
  $('creator-info')!.textContent=creatorListInfo(visible.length,visible.length);
}
interface VisibleCardRequest { page: PageObservation; record: CandidateRecord; footer: HTMLElement; connect: HTMLAnchorElement; }
async function readVisibleCard(filename: string,signal: AbortSignal): Promise<unknown> {
  if(!/^[a-zA-Z0-9][a-zA-Z0-9_.-]*\/[1-9][0-9]*\.json$/.test(filename))throw new Error('Nome dataset non valido');
  if(activeCardFetches>=4)await new Promise<void>(resolve=>waitingCardFetches.push(resolve));else activeCardFetches++;
  try {
    signal.throwIfAborted();
    const response=await fetch('/data/'+filename,{cache:'no-store',credentials:'omit',signal});
    if(!response.ok)throw new Error('Dataset non disponibile');
    return await response.json();
  } finally {const next=waitingCardFetches.shift();if(next)next();else activeCardFetches--;}
}
async function hydrateVisibleCards(requests: VisibleCardRequest[],request: number,signal: AbortSignal): Promise<void> {
  const snapshot=data,version=loadVersion;
  const current=()=>!signal.aborted&&request===cardRequestVersion&&version===loadVersion&&data===snapshot;
  let position=0;
  await Promise.all(Array.from({length:Math.min(4,requests.length)},async()=>{
    while(current()&&position<requests.length) {
      const {page,record,footer,connect}=requests[position++];
      try {
        const transport=snapshot.card_transports?.[pageLanguage(page)];
        if(!transport)throw new Error('Osservazioni compatte non valide');
        const payload=snapshot.visible_cards?snapshot.visible_cards[pageKey(page)]:await readVisibleCard(`${transport.directory}/${page.page_id}.json`,signal);
        if(!current())return;
        if(!isRecord(payload)||!isRecord(payload.page)||!isRecord(payload.candidate_record))throw new Error('Osservazioni compatte non valide');
        const fullPage=payload.page,fullRecord=payload.candidate_record;
        if(payload.format!=='orphan_card_v1'||payload.card_identity!==transport.identity||
          payload.census_page_count!==transport.census_page_count||fullPage.page_id!==page.page_id||
          fullPage.title!==page.title||fullPage.orphan!==true||
          canonicalJSON(ARTICLE_INDEX_FIELDS.map(key=>fullPage[key]??null))!==canonicalJSON(ARTICLE_INDEX_FIELDS.map(key=>page[key]??null))||
          fullRecord.status!==record.status||fullRecord.candidate_count!==record.candidate_count||
          !Array.isArray(fullRecord.candidates))throw new Error('Osservazioni compatte non valide');
        const candidates: unknown[]=fullRecord.candidates;
        if(canonicalJSON(candidates.map(candidate=>isRecord(candidate)?candidate.page_id:null))!==canonicalJSON(record.candidate_ids)||
          candidates.some(candidate=>!isRecord(candidate)||!validEditorialRanking(candidate)||typeof candidate.title!=='string'||!candidate.title.trim()||
            (candidate.out_degree!=null&&(!Number.isSafeInteger(candidate.out_degree)||Number(candidate.out_degree)<0))||
            (candidate.dead_end!=null&&typeof candidate.dead_end!=='boolean')||!Array.isArray(candidate.evidence)||candidate.evidence.length!==1||
            candidate.evidence.some((edge: unknown)=>!isRecord(edge)||typeof edge.language!=='string'||
              !/^[a-z][a-z0-9-]{0,19}$/.test(edge.language)||['all',pageLanguage(page)].includes(edge.language)||
              typeof edge.source_title!=='string'||!edge.source_title.trim()||typeof edge.target_title!=='string'||!edge.target_title.trim()||
              [edge.source_page_id,edge.target_page_id].some(id=>id!=null&&(!Number.isSafeInteger(id)||Number(id)<=0)))))
          throw new Error('Osservazioni compatte non valide');
        validateDataset({metadata:transport.metadata,pages:[fullPage as PageObservation]});
        record.candidates=candidates as Candidate[];
        footer.replaceChildren(fixLink(fixRequest(page,record)),connect);
      } catch(error) {if(current())throw error;}
    }
  }));
}
// These are category labels, not a classification inferred from article titles or topics.
const specialOrphanCategories=new Set([
  'disambigua','disambigue','disambiguazione','disambiguazioni','disanbigua','disanbigue',
  'registar da pagin da desambiguazziun',
  'pagine di disambiguazione','disambiguation','disambiguation pages',
  'pagines de desambiguacio','paginas de desambiguacao','homonymie','homonymies',
  'insiemi di caratteri','set di caratteri','character sets','jeux de caracteres',
  'conjunts de caracters','conjuntos de caracteres'
]);
// Keep in sync with CHARACTER_COMBINATION_CATEGORY in src/store/query.rs.
const characterCombinationCategory=/^combinazion[ei] di (?:[0-9]+ )?(?:caratter[ei]|letter[ae]|cifr[ae])$/;
const redirectOrphanCategories=new Set([
  'redirect','redirects','pagine di redirect','redirezioni','redireccions','redirecionamentos','redirections'
]);
function foldCategoryName(category: string): string {
  return category.normalize('NFD').replace(/\p{M}/gu,'').toLowerCase().replace(/[_\s]+/g,' ').trim();
}
// Exact category labels only; these UI filters do not infer article types.
const nameIndexCategories=['nomi','prenomi','cognomi','given names','surnames','prénoms','patronymes','cognoms','prenoms','sobrenomes','prenomes'];
const setIndexCategories=['set index articles','lists of lists','liste di liste','listes de listes','listas de listas','llistes de llistes'];
const maintenanceCategories=['temporary maintenance holdings','temporary maintenance holdings/rfd'];
const softRedirectCategories=['soft redirect','soft redirects','redirect interwiki','interwiki soft redirects'];
function filterCategoryName(category: string): string {return category.toLowerCase().replaceAll('_',' ').trim();}
function hiddenTargetCategories(): string[] {
  return [
    ...(!$('candidate-show-names')?.checked?nameIndexCategories:[]),
    ...(!$('candidate-show-indexes')?.checked?setIndexCategories:[]),
    ...(!$('candidate-show-maintenance')?.checked?maintenanceCategories:[]),
    ...(!$('candidate-show-redirects')?.checked?softRedirectCategories:[])
  ];
}
const linkFilterIds=['candidate-hide-link-disambiguation','candidate-hide-link-names','candidate-hide-link-redirects'] as const;
function linkFilterActive(id: typeof linkFilterIds[number]): boolean {
  return $(id)?.checked??readPreference('orphanwiki-'+id,'show',['show','hide'])==='hide';
}
function hiddenSuggestedLink(page: PageObservation,candidate: Candidate): boolean {
  if(!linkFilterIds.some(linkFilterActive))return false;
  const category=candidate.category??data.pages.find(source=>source.page_id===candidate.page_id&&pageLanguage(source)===pageLanguage(page))?.category;
  if(typeof category!=='string')return false;
  const normalized=filterCategoryName(category),folded=foldCategoryName(category);
  return Boolean(linkFilterActive('candidate-hide-link-disambiguation')&&specialOrphanCategories.has(folded)&&
      !['insiemi di caratteri','set di caratteri','character sets','jeux de caracteres','conjunts de caracters','conjuntos de caracteres'].includes(folded)||
    linkFilterActive('candidate-hide-link-names')&&nameIndexCategories.includes(normalized)||
    linkFilterActive('candidate-hide-link-redirects')&&(redirectOrphanCategories.has(folded)||softRedirectCategories.includes(normalized)));
}
function orphanRating(page: PageObservation) {
  const key=pageKey(page),vote=explorer.cardVote(key);
  let preview: boolean | null=null,watched: Promise<void> | undefined;
  const selected=()=>authUsername?(vote?.pendingVote===undefined?vote?.positive:vote.pendingVote):preview;
  const group=element('div',null,'candidate-rating review-tooltip-anchor');
  const tooltip=element('span',t('Vota se questa pagina è pertinente alla selezione'),'review-tooltip');
  const status=element('p',null,'candidate-rating-status');
  const label=t('Vota {title}',{title:page.title});
  const reason=!authUsername?'Accedi con Wikimedia per votare.':!vote?'Votazione non disponibile.':'';
  group.setAttribute('role','group');
  group.setAttribute('aria-label',reason?label+'. '+t(reason):label);
  tooltip.id=`candidate-vote-help-${key}`;
  tooltip.setAttribute('role','tooltip');
  const showTooltip=()=>{
    tooltip.hidden=false;
    const {top,bottom}=group.getBoundingClientRect(),spaceBelow=window.innerHeight-bottom;
    tooltip.toggleAttribute('data-above',tooltip.offsetHeight>spaceBelow&&top>spaceBelow);
  };
  group.addEventListener('pointerenter',showTooltip);
  group.addEventListener('focusin',showTooltip);
  status.setAttribute('role','status');
  const options=[true,false];
  const buttons=options.map(positive=>{
    const button=element('button',null,'candidate-vote-button');
    button.type='button';
    const svgNS='http://www.w3.org/2000/svg';
    const icon=document.createElementNS(svgNS,'svg'),outline=document.createElementNS(svgNS,'path');
    for(const [attribute,value] of Object.entries({
      'aria-hidden':'true',viewBox:'0 0 24 24',width:'22',height:'22',fill:'none',
      stroke:'currentColor','stroke-width':'1.8','stroke-linecap':'round','stroke-linejoin':'round',
    }))icon.setAttribute(attribute,value);
    outline.setAttribute('d','M7 10H4a1 1 0 0 0-1 1v9a1 1 0 0 0 1 1h3zm0 0 4.4-6.3a1.5 1.5 0 0 1 2.7.9V10h5a2 2 0 0 1 2 2.3l-1.2 7a2 2 0 0 1-2 1.7H7');
    if(!positive)outline.setAttribute('transform','translate(0 24) scale(1 -1)');
    icon.append(outline);
    button.append(icon);
    button.setAttribute('aria-label',t(positive?'Voto positivo':'Voto negativo'));
    button.setAttribute('aria-describedby',tooltip.id);
    button.disabled=Boolean(authUsername&&!vote);
    button.addEventListener('click',()=>{
      tooltip.hidden=true;
      setVoteNotice('');
      if(!authUsername) {
        preview=positive;render();
        showVoteLogin(vote?{dataset:datasetFile,title:page.title,receipt:vote.receipt,positive,view:{
          order:$('candidate-sort')!.value,search:$('candidate-search')!.value,category:$('candidate-category')!.value,
          offset:explorer.cardOffset,filters:targetFilterIds.map(id=>Boolean($(id)?.checked))
        }}:null,button,()=>{
          preview=null;render();
        });
        return;
      }
      if(!vote)return;
      const saving=explorer.saveCardVote(key,vote,selected()===positive?null:positive);
      if(saving)follow(saving);
    });
    return button;
  });
  group.append(...buttons,tooltip);
  function render() {
    const active=selected();
    buttons.forEach((button,index)=>{
      button.setAttribute('aria-pressed',String(options[index]===active));
    });
  }
  function follow(saving: Promise<void>) {
    status.textContent=t('Salvataggio del voto…');render();
    if(watched===saving)return;
    watched=saving;
    void saving.then(()=>{
      status.textContent=t(vote?.positive===null?'Voto rimosso.':'Voto salvato.');render();
    },error=>{
      status.textContent=t(voteError(error));render();
    });
  }
  if(vote?.saving)follow(vote.saving);
  else {
    if(!vote)status.textContent=t('Votazione non disponibile.');
    render();
  }
  return {group,status};
}
function disableOrphanRatings() {
  for(const button of $('candidate-cards')?.querySelectorAll<HTMLButtonElement>('.candidate-vote-button')??[])button.disabled=true;
}
function candidateCards() {
  if(!deorphanizePage||!selectedLanguage)return;
  if(databaseList('cards',candidateCards))return;
  const request=++cardRequestVersion;cardController.abort();cardController=new AbortController();
  const records=data.link_candidates;
  if(!records)throw new Error('Risultati del confronto mancanti');
  const visible=data.pages;
  const box=$('candidate-cards')!;box.replaceChildren();
  const keys=new Set(visible.map(pageKey)),pending: VisibleCardRequest[]=[];
  for(const [key,record] of Object.entries(records))if(record?.candidate_ids&&!keys.has(key))delete record.candidates;
  for(const page of visible) {
    const record=records[pageKey(page)],count=record?.candidate_count;
    const card=element('article',null,'candidate-card'),body=element('div',null,'candidate-body');
    const header=element('div',null,'candidate-header');
    const rating=orphanRating(page);
    header.append(cardTitle('h3',page.title,pageLanguage(page)),rating.group);
    const hint=element('p',null,'candidate-hint');
    if(count==null)hint.textContent=t('Dati non disponibili');
    else {
      const reviewed=(record?.candidate_ids??record?.candidates?.map(candidate=>candidate.page_id)??[]).filter(id=>closedEdge(page,id)).length;
      hint.append(element('strong',number(reviewed)),'/',element('strong',number(count)),' ',t('pagine valutate'));
    }
    body.append(header,element('p',label(page),'candidate-category'),hint,rating.status);
    const footer=element('div',null,'candidate-footer'),connect=element('a',t('Connetti'),'connect-button');
    connect.href=`/page/${pageLanguage(page)}/${page.page_id}`;
    connect.setAttribute('aria-label',t('Connetti {title}',{title:page.title}));
    footer.append(fixLink(fixRequest(page,record)),connect);card.append(body,footer);box.append(card);
    if(data.card_transports?.[pageLanguage(page)]&&record?.candidate_ids?.length&&!record.candidates&&!reviewedOnly(page,record)) {
      footer.children[0].setAttribute('title',t('Caricamento…'));
      pending.push({page,record,footer,connect});
    }
  }
  if(!visible.length)box.append(element('p',t('Nessuna voce orfana corrispondente.')));
  cardHydration=hydrateVisibleCards(pending,request,cardController.signal);void cardHydration.catch(fail);
}
function renderConnections() {
  const [page]=data.pages;
  if(!page?.orphan)throw new Error('Pagina orfana non presente in questa raccolta');
  const target=$('connection-target')!;target.replaceChildren();
  target.append(element('h2',t('Pagina da collegare')),wikiLink(page.title,pageLanguage(page)),element('p',t('Lingua: {language} · {category}',{language:pageLanguage(page).toUpperCase(),category:label(page)})));
  const record=data.link_candidates?.[pageKey(page)],count=record?.candidate_count;
  const visible=(record?.candidates||[]).filter(candidate=>!hiddenSuggestedLink(page,candidate));
  const search=$('connection-search')!.value.trim().normalize().toLowerCase();
  const matched=visible.filter(candidate=>closedEdge(page,candidate.page_id)===connectionReviewed&&
    (!search||candidate.title.normalize().toLowerCase().includes(search))).sort(candidateOrder);
  const others=$('connection-others')!;
  const canNarrow=!connectionReviewed&&matched.some(candidate=>candidate.local_mention===true)&&matched.some(candidate=>candidate.local_mention!==true);
  $('connection-others-label')!.hidden=!canNarrow;
  const candidates=canNarrow&&!others.checked?matched.filter(candidate=>candidate.local_mention===true):matched;
  setConnectionCopyRequest(fixRequest(page,record && {...record,candidates:connectionReviewed?visible:candidates}));
  const copyButton=$('connection-copy-prompt');
  if(copyButton) {
    copyButton.disabled=!connectionCopyRequest;
    copyButton.textContent=t('Prepara prompt e fonti');
    copyButton.title=t('Prepara il prompt della voce e il wikitesto delle prime cinque candidate disponibili');
  }
  connectionOffset=Math.min(connectionOffset,Math.max(0,Math.ceil(candidates.length/connectionPageSize)-1)*connectionPageSize);
  $('connection-open')!.setAttribute('aria-pressed',String(!connectionReviewed));
  $('connection-reviewed')!.setAttribute('aria-pressed',String(connectionReviewed));
  const box=$('connection-candidates')!;box.replaceChildren();
  $('connection-info')!.textContent=count==null?(t(candidateReasons[record?.status ?? '']||'Confronto tra lingue non ancora disponibile.'))
    :count===0?t('Nessuna pagina candidata individuata con le corrispondenze disponibili.'):t('{n} pagine in questa lista · {shown} visualizzate.',{n:number(candidates.length),shown:number(Math.min(connectionPageSize,candidates.length-connectionOffset))})+(candidates.length?' · '+t('Risultati {from}–{to} · Pagina {page} di {pages}',{from:number(connectionOffset+1),to:number(Math.min(connectionOffset+connectionPageSize,candidates.length)),page:number(connectionOffset/connectionPageSize+1),pages:number(Math.ceil(candidates.length/connectionPageSize))}):'');
  const hidden=(record?.candidates?.length??0)-visible.length;
  if(hidden)$('connection-info')!.textContent+=' '+t('{n} collegamenti nascosti dai filtri.',{n:number(hidden)});
  if(count&&candidates.length===0) {
    const message=search?'Nessuna pagina corrisponde alla ricerca.':
      connectionReviewed?'Nessuna valutazione in questa lista.':'Nessuna pagina da collegare in questa lista.';
    box.append(element('p',t(message)));
  }
  for(const candidate of candidates.slice(connectionOffset,connectionOffset+connectionPageSize)) {
    const card=element('article',null,'candidate-card connection-card'),body=element('div',null,'candidate-body');
    const header=element('div',null,'candidate-header'),heading=cardTitle('h2',candidate.title,pageLanguage(page));
    const badge=reviewBadge(reviewedEdge(page,candidate.page_id));
    if(badge) {
      const titleRow=element('div',null,'connection-reviewed-heading');
      titleRow.append(heading,badge);header.append(titleRow);
    } else header.append(heading);
    if(candidate.local_mention===true)header.append(element('p',t('Titolo dell’orfana nel testo locale'),'muted'));
    if(candidate.dead_end===true)header.append(element('span','Dead-end page','dead-end-badge'));
    body.append(header);
    const proposed=element('div',null,'connection-proposed');
    proposed.append(element('h3',t('Collegamento da valutare in {language}',{language:pageLanguage(page).toUpperCase()})));
    const local=element('p');local.append(wikiLink(candidate.title,pageLanguage(page)),element('span',' → '),wikiLink(page.title,pageLanguage(page)));proposed.append(local);body.append(proposed);
    const evidenceList=candidate.evidence||[];
    const evidenceDetails=element('details',null,'connection-details');
    evidenceDetails.append(element('summary',t('Edizioni di riferimento ({n})',{n:number(referenceCount(candidate))})));
    for(const evidence of evidenceList) {
      const existing=element('div',null,'connection-evidence');existing.append(element('h3',t('Collegamento esistente in {language}',{language:evidence.language.toUpperCase()})));
      const line=element('p');line.append(wikiLink(evidence.source_title,evidence.language),element('span',' → '),wikiLink(evidence.target_title,evidence.language));existing.append(line);evidenceDetails.append(existing);
    }
    if(evidenceList.length)body.append(evidenceDetails);
    const footer=element('div',null,'candidate-footer');footer.append(fixLink(fixRequest(page,record,candidate)));
    const reviewButton=element('button',t('Valuta coppia'),'review-edge');reviewButton.type='button';reviewButton.disabled=Boolean(data.metadata.demo);
    reviewButton.addEventListener('click',()=>showReview({dataset:datasetFile,language:pageLanguage(page),target_id:page.page_id,
      target_title:page.title,sources:[{page_id:candidate.page_id,title:candidate.title}]}));footer.append(reviewButton);
    card.append(body,footer);box.append(card);
  }
  const totalPages=Math.ceil(candidates.length/connectionPageSize),currentPage=connectionOffset/connectionPageSize+1;
  $('connection-pagination')!.hidden=totalPages<=1;
  $('connection-previous')!.disabled=currentPage<=1;
  $('connection-next')!.disabled=currentPage>=totalPages;
  const pages=$('connection-pages')!;pages.replaceChildren();
  const start=Math.max(1,Math.min(currentPage-2,totalPages-4)),end=Math.min(totalPages,start+4);
  const pageNumbers=[...new Set([1,...Array.from({length:Math.max(0,end-start+1)},(_,i)=>start+i),totalPages])].filter(value=>value>0);
  let last=0;
  for(const value of pageNumbers) {
    if(last&&value-last>1)pages.append(element('span','…'));
    const button=element('button',number(value));button.type='button';button.setAttribute('aria-label',t('Pagina {page}',{page:number(value)}));
    if(value===currentPage)button.setAttribute('aria-current','page');
    button.addEventListener('click',()=>changeConnectionPage((value-1)*connectionPageSize));pages.append(button);last=value;
  }
}
function changeConnectionPage(offset: number) {
  connectionOffset=offset;renderConnections();
  $('connection-pages')!.querySelector<HTMLButtonElement>('[aria-current="page"]')?.focus();
}
let datasetEntries: ManifestEntry[] = [];
function languageEntries(language: string): ManifestEntry[] {return datasetEntries.filter(entry=>entry.language===language);}

function installLanguagePicker(languages: string[]) {
  const trigger=$('dataset')!;
  const dialog=element('dialog');dialog.id='dataset-picker';
  dialog.setAttribute('aria-labelledby','dataset-picker-title');
  const heading=element('h2',t('Lingua di Wikipedia'));heading.id='dataset-picker-title';heading.dataset.i18n='Lingua di Wikipedia';
  const close=element('button',t('Chiudi'));close.type='button';close.dataset.i18n='Chiudi';
  const header=element('div',null,'dataset-picker-header');header.append(heading,close);
  const search=element('input');search.type='search';search.autofocus=true;search.autocomplete='off';
  const searchText=element('span',t('Cerca per nome o codice'));searchText.dataset.i18n='Cerca per nome o codice';
  const label=element('label');label.append(searchText,search);
  const results=element('ul',null,'dataset-results');
  const empty=element('p');
  empty.setAttribute('role','status');
  dialog.append(header,label,results,empty);
  document.body.append(dialog);
  trigger.setAttribute('aria-controls',dialog.id);

  const normalize=(text: string)=>text.normalize('NFD').replace(/\p{M}/gu,'').toLowerCase();
  const display=(code: string)=>{
    if(code==='all')return t('Tutte le lingue');
    const name=editionName(code), id=code.toUpperCase();
    return name===id?id:`${name} - ${id}`;
  };
  const refreshTrigger=()=>{
    $('dataset-value')!.textContent=selectedLanguage?display(selectedLanguage):t('Seleziona una lingua');
  };
  const choose=(code: string)=>{
    dialog.close();
    if(code===selectedLanguage)return;
    selectedLanguage=code;
    refreshTrigger();
    refreshDateChoices($('dataset-date')?.value);
    selectDataset();
  };
  const clear=element('button',t('Azzera selezione'));clear.type='button';clear.dataset.i18n='Azzera selezione';
  if(deorphanizePage) {
    dialog.append(clear);
    clear.addEventListener('click',()=>choose(''));
  }
  const renderResults=()=>{
    const query=normalize(search.value).trim();
    const terms=query?query.split(/\s+/):[];
    const priority=(code: string)=>query?(code===query?0:code.startsWith(query)?1:2):code==='all'?0:1;
    const options=languages.map(code=>({
      code,name:display(code),
      keywords:normalize(code==='all'?'all languages tutte le lingue':`${editionName(code,'it')} ${editionName(code,'en')} ${code}`)
    })).filter(({keywords})=>terms.every(term=>keywords.includes(term)));
    const collator=new Intl.Collator(uiLanguage);
    options.sort((a,b)=>priority(a.code)-priority(b.code)||collator.compare(a.name,b.name));
    results.replaceChildren(...options.map(({code,name})=>{
      const option=element('button',name);option.type='button';
      if(code===selectedLanguage)option.setAttribute('aria-current','true');
      option.addEventListener('click',()=>choose(code));
      const row=element('li');row.append(option);return row;
    }));
    empty.textContent=options.length?'':t('Nessuna lingua trovata.');
  };
  refreshLanguagePicker=refreshTrigger;
  refreshTrigger();
  trigger.disabled=false;
  trigger.addEventListener('click',()=>{
    search.value='';
    renderResults();
    clear.hidden=!selectedLanguage;
    dialog.showModal();
    results.scrollTop=0;
    results.querySelector('[aria-current="true"]')?.scrollIntoView({block:'nearest'});
  });
  close.addEventListener('click',()=>dialog.close());
  dialog.addEventListener('close',()=>trigger.focus({preventScroll:true}));
  search.addEventListener('input',renderResults);
  dialog.addEventListener('keydown',event=>{
    if(event.isComposing)return;
    if(event.key==='Escape') {
      event.preventDefault();
      dialog.close();
      return;
    }
    const buttons=Array.from(results.querySelectorAll('button'));
    if(event.target===search&&event.key==='Enter') {
      event.preventDefault();
      if(search.value.trim()&&buttons.length===1)buttons[0].click();
      else buttons[0]?.focus();
    } else if(event.key==='ArrowDown'||event.key==='ArrowUp') {
      const index=buttons.findIndex(button=>button===event.target);
      if(event.target!==search&&index<0)return;
      event.preventDefault();
      const next=index+(event.key==='ArrowDown'?1:-1);
      if(next===-1)search.focus();
      else buttons[next]?.focus();
    }
  });
}

function refreshDateChoices(preferred='latest') {
  const dates=$('dataset-date');if(!dates)return;
  const available=[...new Set(languageEntries(selectedLanguage).map(entry=>entry.date.slice(0,10)))].sort().reverse();
  dates.replaceChildren(new Option(t('Ultima disponibile'),'latest'),...available.map(date=>new Option(date,date)));
  dates.value=available.includes(preferred)?preferred:'latest';
}
function selectedEntry(): ManifestEntry | undefined {
  const choices=languageEntries(selectedLanguage);
  const date=$('dataset-date')?.value??'latest';
  return date==='latest'?choices[0]:choices.find(entry=>entry.date.startsWith(date));
}
function datasetLinks(entry?: ManifestEntry) {
  const edition=entry?`/${entry.language}`:'';
  $('articles-link')!.href='/articles'+edition;
  $('creators-link')!.href='/creators'+edition;
  $('deorphanize-link')!.href='/deorphanize'+(entry?.kind==='aggregate'?'':edition);
}
function selectDataset() {
  const entry=selectedEntry();
  const path=entry?`/${datasetSection}/${entry.language}`:`/${datasetSection}`;
  window.history.replaceState(window.history.state,'',path+window.location.hash);
  if(entry)void load(entry).catch(fail);
  else if(deorphanizePage)clearLanguageSelection();
}
function clearLanguageSelection() {
  resetRemoteList();
  ++loadVersion;datasetController.abort();
  ++cardRequestVersion;cardController.abort();cardHydration=Promise.resolve();
  ++profileRequestVersion;profileController.abort();
  closePrompt();lastError=null;
  document.body.dataset.loading='true';
  if($('dataset-date'))$('dataset-date')!.disabled=true;
  $('profile-apply')!.disabled=true;
  $('candidate-cards')!.replaceChildren();$('candidate-info')!.textContent='';
  $('status')!.hidden=false;$('status')!.textContent=t('Seleziona una lingua per visualizzare le voci orfane.');
  datasetLinks();
}
async function load(entry: ManifestEntry, guestVote?: GuestVote) {
  resetRemoteList();
  disableOrphanRatings();
  closePrompt();
  ++cardRequestVersion;cardController.abort();cardHydration=Promise.resolve();
  const version=++loadVersion;
  datasetController.abort();datasetController=new AbortController();
  const signal=datasetController.signal;
  ++profileRequestVersion;
  profileController.abort();profileController=new AbortController();
  if($('profile-apply'))$('profile-apply')!.disabled=deorphanizePage;
  if($('dataset-date'))$('dataset-date')!.disabled=false;
  if($('profile-sort-option'))$('profile-sort-option')!.disabled=true;
  if($('candidate-sort')?.value==='personalized')$('candidate-sort')!.value=DEFAULT_CARD_ORDER;
  setConnectionCopyRequest(null);
  if($('connection-copy-prompt')!)$('connection-copy-prompt')!.disabled=true;
  document.body.dataset.loading='true';
  $('status')!.hidden=false;
  $('status')!.textContent=t('Caricamento…');

  for(const id of ['candidate-search','candidate-category','article-search','creator-search','article-category','article-macro'] as const)if($(id)!)$(id)!.value='';
  if(guestVote) {
    const {view}=guestVote,sort=$('candidate-sort')!;
    targetFilterIds.forEach((id,index)=>{$(id)!.checked=view.filters[index];});
    if([...sort.options].some(option=>option.value===view.order&&!option.disabled)) {
      sort.value=view.order;
      $('candidate-search')!.value=view.search;
      $('candidate-category')!.value=view.category;
      explorer.restoreCardOffset(view.offset);
    } else {
      // Personalized ranking can be rebuilt only on explicit profile submission.
      $('candidate-search')!.value=guestVote.title;
    }
  }
  curvesLoading=false;
  const editorial=deorphanizePage||connectionsPage;
  datasetFile=entry.file;
  if(editorial)resetReviews();
  try {
    const [summary,detail]=await Promise.all([
      readSummary(entry,signal,publication,$('chart-type')?.value==='cumulative'),
      connectionsPage?readConnections(entry,routePageID,signal):undefined,
      editorial?loadSharedReviews(signal):undefined,
    ]);
    if(version!==loadVersion)return;
    precomputed=summary;
    data=detail??{metadata:summary.metadata,pages:[],link_candidates:{}};
    for(const id of ['article-explorer','creator-explorer']) {
      const section=document.getElementById(id);
      if(section)section.hidden=entry.explorers===false;
    }
  } catch(error) {
    if(signal.aborted||version!==loadVersion)return;
    throw error;
  }
  connectionOffset=0;
  datasetLinks(entry);
  refreshCategoryChoices();
  if($('profile-apply'))$('profile-apply')!.disabled=false;
  lastError=null;
  document.body.dataset.loading='false';
  renderDataset();renderAuth();
  if(!connectionsPage)await explorer.hydration;
  if(deorphanizePage)await cardHydration;
  if(version!==loadVersion)return;
  if(deorphanizePage&&profileContributions){const profileVersion=++profileRequestVersion;void scoreProfile(profileContributions,profileVersion).catch(error=>{
    if(profileVersion===profileRequestVersion)$('profile-status')!.textContent=t('Personalizzazione non disponibile: {error}',{error:String(error)});
  });}
}
function refreshCategoryChoices() {
  for(const prefix of ['candidate','article'])if($(prefix+'-categories')!) {
    $(prefix+'-categories')!.replaceChildren();
    const mode=prefix==='article'?$('article-classification')?.value||'categories':'categories';
    const names=mode==='macro'?Object.keys(topicTaxonomy):mode==='topics'?[...topicDisplayNames.values()]:
      [...new Set(precomputed.reports.categories.map(row=>row.label))].sort();
    const hideDisambiguation=prefix==='candidate'&&!$('candidate-show-disambiguation')?.checked;
    for(const name of names) {
      if(hideDisambiguation) {
        const category=foldCategoryName(data.metadata.kind==='aggregate'?name.replace(/^[A-Z0-9-]+ · /,''):name);
        if(specialOrphanCategories.has(category)||characterCombinationCategory.test(category))continue;
      }
      $(prefix+'-categories')!.append(new Option(name,name));
    }
    if(prefix==='article')for(const id of ['article-category-label','article-category-heading'])if($(id)!)$(id)!.textContent=t(mode==='macro'?'Macrotema':mode==='topics'?'Tema':'Categoria');
    if(prefix==='article') {
      $('article-category-control')!.hidden=mode==='macro';
      $('article-macro-control')!.hidden=mode!=='macro';
      const selected=$('article-macro')!.value;
      $('article-macro')!.replaceChildren(new Option(t('Tutti i macrotemi'),''),...Object.keys(topicTaxonomy).map(name=>new Option(name,name)));
      $('article-macro')!.value=Object.hasOwn(topicTaxonomy,selected)?selected:'';
      $('article-category')!.placeholder=t(mode==='topics'?'Tema':'Categoria');
    }
  }
}
function renderDataset() {
  if(document.body.dataset.loading==='true')return;
  if(deorphanizePage&&!selectedLanguage)return;
  if($('dataset-date'))$('dataset-date')!.children[0].textContent=t('Ultima disponibile');
  if($('creator-sort'))for(const child of $('creator-sort')!.children) {
    const option=child as HTMLOptionElement;
    if(option.value==='articles-desc')option.textContent=t(creatorMode()==='history'?'Più voci attribuite':'Più voci create');
    if(option.value==='articles-asc')option.textContent=t(creatorMode()==='history'?'Meno voci attribuite':'Meno voci create');
  }
  const orphanRule=data.metadata.orphan_rule;
  const status=$('status')!;
  status.className=data.metadata.demo?'demo':'';
  status.textContent=data.metadata.demo?t('DEMO · Dati sintetici per verificare il sistema. Questi non sono risultati di Wikipedia.'):
    orphanRule==='eligible_target_zero_mainspace_incoming_v1'?t('La selezione delle orfane richiede zero link entranti da altre pagine del namespace principale ed esclude disambigue, indici di nomi, indici di insiemi, liste di liste e soft redirect riconoscibili nei dump. I link delle note iniziali restano inclusi nel conteggio.'):
    orphanRule==='mixed_per_language'?t('La definizione di voce orfana varia fra le raccolte dell’aggregato.'):'';
  status.hidden=status.textContent==='';
  if(connectionsPage) {renderConnections();return;}
  if(deorphanizePage) {
    candidateCards();return;
  }
  const report=precomputed.reports.overview;
  $('metrics')!.replaceChildren();
  const creatorAvailable=creatorsAvailable();
  const metrics=creatorsPage ? [
    ['Pagine orfane',number(report.orphans)],
    [creatorMode()==='history'?'Orfane con creatore storico ricostruito':'Orfane con creatore attribuito',creatorAvailable?`${number(report.attributed_orphans)} / ${number(report.orphans)}`:'—'],
    [creatorMode()==='history'?'Creatori storici distinti delle orfane':'Creatori distinti delle orfane attribuite',creatorAvailable?number(report.distinct_creators):'—'],
    ['Orfane senza creatore attribuito',number(report.missing_creators)],
  ] : [['Voci analizzate',number(report.total)],['Pagine orfane',number(report.orphans)],['Percentuale orfane',report.percent===null?'—':number(report.percent)+'%'],['Senza link uscenti',number(report.dead_ends)]];
  for(const [name,value] of metrics) {
    const card=element('div',t(name),'metric');card.append(element('strong',value));$('metrics')!.append(card);
  }
  renderCharts();articleList();creatorList();
}
async function loadCurves(entry: ManifestEntry,signal: AbortSignal) {
  curvesLoading=true;
  try {
    const full=await readSummary(entry,signal,publication,true);
    if(signal.aborted)return;
    if(full.census_page_count!==precomputed.census_page_count||
       canonicalJSON(full.metadata)!==canonicalJSON(precomputed.metadata))throw new Error('Riepilogo non valido');
    precomputed=full;
    if($('chart-type')?.value==='cumulative')renderCharts();
  } catch(error) {
    if(!signal.aborted&&$('chart-type')?.value==='cumulative') {
      $('chart-type')!.value='percent';
      renderCharts();
      fail(error);
    }
  } finally {if(!signal.aborted)curvesLoading=false;}
}
function renderCharts() {
  if(document.body.dataset.loading==='true')return;
  if(!curvesLoading&&$('chart-type')?.value==='cumulative'&&
    Object.values(precomputed.reports.numeric).some(metric=>metric.available&&metric.groups.some(group=>group.known&&!group.cumulative))) {
    const entry=selectedEntry();
    if(entry)void loadCurves(entry,datasetController.signal);
  }
  if(creatorsPage) {creatorCharts();historyCharts();}
  else {
    categories();
    paperProfiles();
    distribution('age','age_days','anni');
    distribution('length','length_bytes','byte');
  }
}
function populateLlmProviders() {
  const select=$('llm-provider');if(!select)return;
  const keys=llmProviders[liftWingKey]?[liftWingKey,...manualProviderKeys]:manualProviderKeys;
  select.replaceChildren(...keys.map(key=>new Option(t(llmProviders[key].name),key)));
  select.value=llmProvider;
}
let lastError: Error | null = null;
function fail(cause: unknown) {const error=cause instanceof Error?cause:new Error(String(cause));lastError=error;$('status')!.hidden=false;$('status')!.textContent=t('Impossibile caricare: {error}. Esegui la pipeline dei dump e servi la cartella web tramite HTTP.',{error:t(error.message)});}
function renderLanguage() {
  applyTranslations();
  renderAuth();populateLlmProviders();
  if(data) {refreshCategoryChoices();renderDataset();}
  if(lastError)fail(lastError);
}
applyTranslations();
$('ui-language-toggle')!.addEventListener('click',()=>{
  closePrompt();
  setUILanguage(uiLanguage==='it'?'en':'it');savePreference('orphanwiki-language',uiLanguage);renderLanguage();
});
$('theme-toggle')!.addEventListener('click',()=>{
  theme=document.documentElement.dataset.theme==='light'?'dark':'light';savePreference('orphanwiki-theme',theme);applyTheme();
});
systemTheme?.addEventListener?.('change',()=>{if(theme==='system')applyTheme();});
window.addEventListener('pageshow',event=>{
  if(!event.persisted)return;
  theme=readPreference('orphanwiki-theme',theme,['system','light','dark']);
  const language=readPreference('orphanwiki-language',uiLanguage,['it','en']);
  if(language===uiLanguage)applyTheme();
  else {closePrompt();setUILanguage(language);renderLanguage();}
});
if($('llm-provider')!) {
  populateLlmProviders();
  $('llm-provider')!.addEventListener('change',()=>{
    const value=$('llm-provider')!.value;if(!Object.hasOwn(llmProviders,value)){$('llm-provider')!.value=llmProvider;return;}
    closePrompt();
    llmProvider=value;savePreference(llmPreference(),value);
    if(data) {if(deorphanizePage)candidateCards();if(connectionsPage)renderConnections();}
  });
}
$('llm-prompt-copy')?.addEventListener('click',()=>copyPrompt());
$('llm-prompt-copy-text')?.addEventListener('click',()=>copyPrompt('prompt'));
$('llm-prompt-copy-sources')?.addEventListener('click',()=>copyPrompt('sources'));
$('llm-prompt-debug')?.addEventListener('change',updatePreparedPrompt);
$('llm-prompt-split')?.addEventListener('change',updatePreparedPrompt);
$('connection-copy-prompt')?.addEventListener('click',()=>{void copyConnectionPrompt().catch(fail);});
$('llm-prompt-close')?.addEventListener('click',closePrompt);
$('llm-prompt-finished')?.addEventListener('click',()=>{if(activePromptReview)void showReview(activePromptReview);});
$('review-close')?.addEventListener('click',closeReview);
$('review-dialog')?.addEventListener('cancel',event=>{event.preventDefault();closeReview();});
document.addEventListener('keydown',event=>{
  if(event.key!=='Escape'||event.defaultPrevented)return;
  for(const tooltip of document.querySelectorAll<HTMLElement>('.review-tooltip-anchor:is(:hover,:focus-visible,:has(:focus-visible)) .review-tooltip:not([hidden])')) {
    tooltip.hidden=true;
    event.preventDefault();
  }
});
$('llm-prompt')?.addEventListener('cancel',event=>{event.preventDefault();closePrompt();});
$('proposal-close')?.addEventListener('click',closePrompt);
$('proposal-retry')?.addEventListener('click',()=>{void submitProposals();});
$('proposal-dialog')?.addEventListener('cancel',event=>{event.preventDefault();closePrompt();});
window.addEventListener('pagehide',closePrompt);
$('chart-type')?.addEventListener('change',()=>{if(data&&document.body.dataset.loading!=='true')renderCharts();});
$('category-metric')?.addEventListener('change',()=>{if(data)categories();});
for(const id of ['topics-full-metric','topics-paper-metric'])$(id)?.addEventListener('change',()=>{if(data)paperProfiles();});
for(const id of ['candidate-search','candidate-category','candidate-sort']) $(id)?.addEventListener('input',()=>{if(data)candidateCards();});
if(deorphanizePage) {
  const button=$('candidate-hidden')!,options=$('candidate-hidden-options')!;
  const open=(visible: boolean)=>{
    options.hidden=!visible;button.setAttribute('aria-expanded',String(visible));
    const anchor=button.getBoundingClientRect?.(),origin=options.offsetParent?.getBoundingClientRect();
    if(!visible||!anchor||!origin)return;
    const above=anchor.top-12,below=window.innerHeight-anchor.bottom-12;
    const upwards=below<320&&above>below;
    options.style.maxHeight=Math.max(120,Math.min(620,upwards?above:below))+'px';
    options.style.top=upwards?'auto':(anchor.bottom-origin.top+6)+'px';
    options.style.bottom=upwards?(origin.bottom-anchor.top+6)+'px':'auto';
    const width=options.getBoundingClientRect().width;
    options.style.left=(Math.max(12,Math.min(anchor.right-width,window.innerWidth-width-12))-origin.left)+'px';
    options.style.right='auto';
  };
  open(false);
  button.addEventListener('click',()=>open(Boolean(options.hidden)));
  $('candidate-hidden-control')!.addEventListener('keydown',event=>{
    if(event.key==='Escape'&&!options.hidden){event.preventDefault();open(false);button.focus();}
  });
}
for(const id of targetFilterIds)$(id)?.addEventListener('change',()=>{
  if(data) {
    if(id==='candidate-show-disambiguation')refreshCategoryChoices();
    candidateCards();
  }
});
for(const id of linkFilterIds) {
  const node=$(id);if(!node)continue;
  node.checked=readPreference('orphanwiki-'+id,'show',['show','hide'])==='hide';
  node.addEventListener('change',()=>{
    savePreference('orphanwiki-'+id,node.checked?'hide':'show');
    closePrompt();connectionOffset=0;
    if(data){if(deorphanizePage)candidateCards();else if(connectionsPage)renderConnections();}
  });
}
$('auth-menu')?.addEventListener('keydown',event=>{
  if(event.key==='Escape') {event.preventDefault();$('auth-menu')!.open=false;$('auth-toggle')!.focus();}
});
$('auth-login')?.addEventListener('click',()=>{void login();});
$('auth-logout')?.addEventListener('click',()=>{void logout();});
$('vote-login')?.addEventListener('click',()=>{if(guestRating?.vote)void login(guestRating.vote);});
$('vote-login-cancel')?.addEventListener('click',closeVoteLogin);
$('vote-login-dialog')?.addEventListener('cancel',event=>{event.preventDefault();closeVoteLogin();});
$('profile-apply')?.addEventListener('click',()=>{if(data)void applyProfile().catch(fail);});
for(const id of ['article-search','article-category','article-group','article-sort']) $(id)?.addEventListener('input',()=>{if(data)articleList();});
$('article-macro')?.addEventListener('change',()=>{if(data)articleList();});
for(const id of ['creator-search','creator-sort']) $(id)?.addEventListener('input',()=>{if(data)creatorList();});
$('article-classification')?.addEventListener('change',()=>{if(data){$('article-category')!.value='';$('article-macro')!.value='';refreshCategoryChoices();articleList();}});
$('article-more')?.addEventListener('click',()=>stepListPage('articles',1));
$('creator-more')?.addEventListener('click',()=>stepListPage('creators',1));
$('article-previous')?.addEventListener('click',()=>stepListPage('articles',-1));
$('creator-previous')?.addEventListener('click',()=>stepListPage('creators',-1));
$('candidate-previous')?.addEventListener('click',()=>stepListPage('cards',-1));
$('connection-previous')?.addEventListener('click',()=>changeConnectionPage(connectionOffset-connectionPageSize));
$('connection-next')?.addEventListener('click',()=>changeConnectionPage(connectionOffset+connectionPageSize));
$('connection-others')?.addEventListener('change',()=>{if(data){connectionOffset=0;renderConnections();}});
$('connection-search')?.addEventListener('input',()=>{if(data){connectionOffset=0;renderConnections();}});
$('connection-open')?.addEventListener('click',()=>{connectionReviewed=false;connectionOffset=0;renderConnections();});
$('connection-reviewed')?.addEventListener('click',()=>{connectionReviewed=true;connectionOffset=0;renderConnections();});
$('candidate-more')?.addEventListener('click',()=>stepListPage('cards',1));
const explorer=createExplorer({get data(){return data;},get datasetFile(){return datasetFile;},get loadVersion(){return loadVersion;},get authUsername(){return authUsername;},
 get precomputed(){return precomputed;},pageKey,hiddenTargetCategories,creatorListInfo,
 setCreators(rows){creatorRows=rows;},abortCards(){++cardRequestVersion;cardController.abort();disableOrphanRatings();},
 render(kind){(kind==='articles'?articleList:kind==='creators'?creatorList:candidateCards)();},fail});
const {resetRemoteList,databaseList,stepListPage}=explorer;
configureProfile({get datasetEntries(){return datasetEntries;},get topicDisplayNames(){return topicDisplayNames;}});
configureEditorial({
 get data(){return data;}, get datasetFile(){return datasetFile;}, get loadVersion(){return loadVersion;},
 get authEnabled(){return authEnabled;}, get authUsername(){return authUsername;},
 get llmProvider(){return llmProvider;}, get llmProviders(){return llmProviders;},
 pageLanguage,pageKey,hiddenSuggestedLink,validUsername,loadAuth,renderDataset,wikimediaAPI,fail
});
export const dashboardReady=(async()=>{
  const guestVote=deorphanizePage?takeGuestVote():null;
  const session=loadAuth().catch(()=>{
    authEnabled=false;authError='Accesso Wikimedia non disponibile al momento. Riprova.';renderAuth();
  });
  for(const label of topicLabels) {
    const separator=label.indexOf('.'),parent=label.slice(0,separator),child=label.slice(separator+1);
    (topicTaxonomy[parent]??=[]).push(child);topicDisplayNames.set(label,parent+' · '+child);
  }
  const response=await (window.dashboardManifest??fetch('/data/manifest.json',{cache:'no-store'}));
  delete window.dashboardManifest;
  if(!response?.ok)throw new Error('Nessuna raccolta presente');
  publication=response.headers.get('x-collection-sha256')??'';
  const entries=validateManifest(await response.json()).filter(entry=>!entry.demo).sort((a,b)=>b.date.localeCompare(a.date)||
    (b.published_at??'').localeCompare(a.published_at??'')||b.file.localeCompare(a.file));if(!entries.length)throw new Error('Nessuna raccolta reale presente');
  datasetEntries=entries;
  for(const entry of entries) {
    if(!/^[a-zA-Z0-9_.-]+\.json$/.test(entry.file))throw new Error('Nome dataset non valido');
  }
  const matching=routeLanguage?languageEntries(routeLanguage)[0]:undefined;
  if(deorphanizePage||connectionsPage)await session;
  const resumedVote=guestVote&&matching?.file===guestVote.dataset?guestVote:null;
  if(guestVote) {
    if(resumedVote&&authUsername)await finishGuestVote(resumedVote);
    else setVoteNotice('Voto annullato.');
  }
  if(routeLanguage&&!matching)throw new Error('Raccolta richiesta non disponibile');
  if(connectionsPage) {
    if(!matching)throw new Error('Raccolta richiesta non disponibile');
    await load(matching);return;
  }
  const languages=[...new Set(entries.map(entry=>entry.language))].filter(language=>!deorphanizePage||language!=='all').sort();
  if(!languages.length)throw new Error('Nessuna raccolta reale presente');
  selectedLanguage=deorphanizePage&&(!matching||matching.language==='all')?'':matching?.language??(languages.includes('all')?'all':languages[0]);
  installLanguagePicker(languages);
  refreshDateChoices();
  $('dataset-date')?.addEventListener('change',selectDataset);
  if(deorphanizePage&&!selectedLanguage) {
    clearLanguageSelection();return;
  }
  const initial=matching??selectedEntry();
  if(!initial)throw new Error('Nessuna raccolta reale presente');
  await load(initial,resumedVote??undefined);
})().catch(fail);

let chartResizeTimer: ReturnType<typeof setTimeout> | undefined;
window.addEventListener('resize',()=>{
  clearTimeout(chartResizeTimer);
  chartResizeTimer=setTimeout(()=>{
    if(data&&!connectionsPage&&!deorphanizePage) renderCharts();
  },150);
});
