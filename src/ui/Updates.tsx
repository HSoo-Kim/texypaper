import { useCallback, useEffect, useId, useRef, useState } from 'react';
import { Channel } from '@tauri-apps/api/core';
import { native, normalizeError } from '../api';
import { useI18n } from './i18n';
import { Icon } from './Icon';
import type { AppSettings } from './theme';
export type UpdateStatus={kind:'unconfigured'|'disabled'|'idle'|'current'|'available'|'error';currentVersion:string;latestVersion?:string;releaseUrl?:string;notes?:string;summaries?:Partial<Record<'ko'|'en'|'notes',string[]>>;canInstall?:boolean;checkedAt?:number;error?:string};
export type UpdateInstall={phase:'idle'|'downloading'|'ready'|'failed';received:number;total:number;error?:string};
export type UpdateController={status:UpdateStatus|null;available:UpdateStatus|null;busy:boolean;check:(force?:boolean)=>Promise<void>;install:UpdateInstall;download:()=>Promise<'ready'|'cancelled'|'failed'|'busy'>;cancel:()=>void;detailsOpen:boolean;setDetailsOpen:(open:boolean)=>void;};
/** At most three bullets: the release's own summary for this language, else its note bullets. */
export function updateSummary(status:UpdateStatus,locale:'ko'|'en'):string[]{const summaries=status.summaries??{};return (summaries[locale]??summaries.notes??summaries[locale==='ko'?'en':'ko']??[]).slice(0,3);}
const megabytes=(bytes:number)=>(bytes/1048576).toFixed(1);
/** Startup check, then hourly; the native cache answers repeats within the hour without a request. */
const CHECK_INTERVAL_MS=60*60*1000;
export function useUpdates(settings:AppSettings['updates']):UpdateController{
  const [status,setStatus]=useState<UpdateStatus|null>(null),[available,setAvailable]=useState<UpdateStatus|null>(null),[busy,setBusy]=useState(false);const checking=useRef(false),sequence=useRef(0);
  const [install,setInstall]=useState<UpdateInstall>({phase:'idle',received:0,total:0});const downloading=useRef(false);
  // The version whose summary card is open. Each newly found version opens it once per run, like FolderSplitter's notice; closing it leaves the badge.
  const [details,setDetails]=useState<string|null>(null);const announced=useRef<string|null>(null);
  const receive=useCallback((value:UpdateStatus)=>{setStatus(value);if(value.kind==='available'){setAvailable(value);if(value.latestVersion&&announced.current!==value.latestVersion){announced.current=value.latestVersion;setDetails(value.latestVersion);}}else if(value.kind==='current')setAvailable(null);},[]);
  const check=useCallback(async(force=false)=>{if(checking.current)return;checking.current=true;setBusy(true);const requestId=++sequence.current;try{const value=await native<UpdateStatus>('update_check',{force});if(requestId===sequence.current)receive(value);}catch(error){setStatus(previous=>({kind:'error',currentVersion:previous?.currentVersion??'',error:normalizeError(error).message}));}finally{checking.current=false;setBusy(false);}},[receive]);
  // The native side downloads the installer it cached for this release and checks its size, SHA-256 and version; nothing runs yet.
  const download=useCallback(async():Promise<'ready'|'cancelled'|'failed'|'busy'>=>{
    if(downloading.current)return 'busy';downloading.current=true;
    const progress=new Channel<{received:number;total:number}>();
    // A late progress message must not turn a finished or cancelled download back into "downloading".
    progress.onmessage=({received,total})=>setInstall(current=>current.phase==='downloading'?{phase:'downloading',received,total}:current);
    setInstall({phase:'downloading',received:0,total:0});
    try{await native('update_download',{onProgress:progress});setInstall(current=>({...current,phase:'ready'}));return 'ready';}
    catch(error){const failure=normalizeError(error),cancelled=failure.code==='UPDATE_CANCELLED';setInstall({phase:cancelled?'idle':'failed',received:0,total:0,error:cancelled?undefined:failure.message});return cancelled?'cancelled':'failed';}
    finally{downloading.current=false;}
  },[]);
  const cancel=useCallback(()=>{void native('update_cancel').catch(()=>{});},[]);
  useEffect(()=>{let active=true;const requestId=++sequence.current;void native<UpdateStatus>('update_status').then(value=>{if(active&&requestId===sequence.current)receive(value);}).catch(()=>{});return()=>{active=false;};},[receive]);
  useEffect(()=>{if(settings?.enabled===false)return;void check(false);const interval=window.setInterval(()=>void check(false),CHECK_INTERVAL_MS);return()=>clearInterval(interval);},[settings?.enabled,settings?.feedUrl,check]);
  const version=available?.latestVersion??null;
  const setDetailsOpen=useCallback((open:boolean)=>setDetails(open?version:null),[version]);
  return {status,available,busy,check,install,download,cancel,detailsOpen:!!version&&details===version,setDetailsOpen};
}
/** Whether {@link UpdateNotice} shows anything, so Home only places its floating badge when needed. */
export const hasUpdateNotice=(updates:UpdateController)=>!!updates.available||updates.status?.kind==='unconfigured';
/** Bottom-left badge; the pop-up card above it holds up to three summary points and the release link, and never takes layout space. */
export function UpdateNotice({updates,onConfigure,onInstall}:{updates:UpdateController;onConfigure:()=>void;onInstall:()=>void}){
  const {t,locale}=useI18n();const release=updates.available;const [openError,setOpenError]=useState<string|null>(null);const cardId=useId();
  const root=useRef<HTMLDivElement>(null),popup=!!release&&updates.detailsOpen,{setDetailsOpen}=updates;
  // Like FolderSplitter's notice: it pops up unasked, so a click or a key anywhere else puts it away; the badge stays.
  useEffect(()=>{if(!popup)return;const away=(event:Event)=>{if(!root.current?.contains(event.target as Node))setDetailsOpen(false);};document.addEventListener('pointerdown',away,true);document.addEventListener('keydown',away,true);return()=>{document.removeEventListener('pointerdown',away,true);document.removeEventListener('keydown',away,true);};},[popup,setDetailsOpen]);
  if(release){
    const summary=updateSummary(release,locale),{phase,received,total,error}=updates.install,percent=total?Math.floor(received*100/total):0,open=updates.detailsOpen;
    // One click downloads and verifies, then quits through the usual save/stop prompts to install and restart. A failure reopens the card with the reason.
    const start=async()=>{const result=await updates.download();if(result==='ready')onInstall();else if(result==='failed')updates.setDetailsOpen(true);};
    const close=t('요약 닫기','Close summary');
    return <div className="update-notice" ref={root} data-testid="update-notice" role="region" aria-label={t('업데이트','Update')}>
      {open&&<section className="update-card" id={cardId} data-testid="update-details" aria-label={t(`TexyPaper ${release.latestVersion} 변경 사항`,`What's new in TexyPaper ${release.latestVersion}`)} onKeyDown={event=>{if(event.key==='Escape'){event.stopPropagation();updates.setDetailsOpen(false);}}}>
        <header><strong>{t('새 버전','New version')} TexyPaper {release.latestVersion}</strong><button data-testid="update-details-close" aria-label={close} title={close} onClick={()=>updates.setDetailsOpen(false)}><Icon name="close" size={14}/></button></header>
        {summary.length>0&&<ul className="update-summary" data-testid="update-summary">{summary.map((item,index)=><li key={index}>{item}</li>)}</ul>}
        {phase==='failed'&&<p role="alert" data-testid="update-error">{t('업데이트를 준비하지 못했습니다.','Could not prepare the update.')} {error}</p>}
        {openError&&<p role="alert">{t('릴리스 페이지를 열 수 없습니다.','Could not open the release page.')} {openError}</p>}
        {updates.status?.error&&<p className="muted">{t('최근 확인은 실패했지만 확인된 새 버전 알림은 유지합니다.','The latest check failed; the confirmed release is still shown.')}</p>}
        <footer>{!release.canInstall&&<span className="muted">{t('이 실행본은 앱 안에서 업데이트할 수 없습니다.','This copy cannot update itself.')}</span>}<button data-testid="update-open" disabled={!release.releaseUrl} onClick={()=>{if(!release.releaseUrl)return;setOpenError(null);void native('open_external_url',{url:release.releaseUrl}).catch(error=>setOpenError(normalizeError(error).message));}}>{t('릴리스 확인','View release')}</button></footer>
      </section>}
      <button className="update-badge" data-testid="update-toggle" aria-expanded={open} aria-controls={open?cardId:undefined} title={open?close:t('변경 사항 보기','Show what changed')} onClick={()=>updates.setDetailsOpen(!open)}><Icon name="download" size={12}/><span>{t('새 버전','New version')} <strong>TexyPaper {release.latestVersion}</strong></span></button>
      {release.canInstall&&(phase==='downloading'
        ?<><span role="status" data-testid="update-progress">{t(`다운로드 중 ${percent}%`,`Downloading ${percent}%`)} <span className="muted">({megabytes(received)} / {megabytes(total)} MB)</span></span><progress className="update-progress" max={total||1} value={received} aria-label={t('업데이트 다운로드','Update download')}/><button data-testid="update-cancel" onClick={updates.cancel}>{t('취소')}</button></>
        :phase==='ready'
          ?<button className="update-primary" data-testid="update-restart" onClick={onInstall}>{t('다시 시작하여 업데이트','Restart to update')}</button>
          :<button className="update-primary" data-testid="update-install" onClick={()=>void start()}>{t('업데이트','Update')}</button>)}
    </div>;
  }
  if(updates.status?.kind==='unconfigured')return <div className="update-unconfigured">
    <span>{t('업데이트 릴리스 주소가 아직 설정되지 않았습니다.','No release feed is configured yet.')}</span>
    <button data-testid="update-configure" onClick={onConfigure}>{t('업데이트 알림 설정','Configure update notifications')}</button>
  </div>;
}
export function UpdateSettings({settings,onChange,updates}:{settings:AppSettings;onChange:(patch:Partial<AppSettings>)=>void;updates:UpdateController}){
  const {t}=useI18n();const [feed,setFeed]=useState(settings.updates?.feedUrl??''),[validation,setValidation]=useState('');useEffect(()=>setFeed(settings.updates?.feedUrl??''),[settings.updates?.feedUrl]);
  const enabled=settings.updates?.enabled!==false,status=updates.status;
  const save=()=>{try{if(feed.trim()){const url=new URL(feed.trim());if(url.protocol!=='https:'||url.username||url.password||url.search||url.hash)throw new Error();}setValidation('');onChange({updates:{enabled,feedUrl:feed.trim()}});}catch{setValidation(t('사용자 정보·쿼리·조각이 없는 HTTPS 주소를 입력하세요.','Enter an HTTPS URL without credentials, query parameters, or a fragment.'));}};
  return <section className="update-settings"><h2>{t('업데이트 알림','Update notifications')}</h2><label className="check"><input data-testid="updates-enabled" type="checkbox" checked={enabled} onChange={event=>onChange({updates:{enabled:event.target.checked,feedUrl:settings.updates?.feedUrl??''}})}/>{t('새 버전이 있으면 하단에 계속 알림 표시','Keep a bottom notification when a new release is available')}</label><label>{t('릴리스 피드 또는 GitHub 저장소','Release feed or GitHub repository')}<input data-testid="updates-feed" type="url" value={feed} onChange={event=>setFeed(event.target.value)} placeholder="https://github.com/HSoo-Kim/texypaper" spellCheck={false}/></label><p className="muted">{t('실제 배포 저장소나 HTTPS latest.json 주소가 필요합니다. 자동으로 설치하지 않습니다. 알림에서 업데이트를 누르면 GitHub 릴리스의 설치 파일을 받아 크기·SHA-256·버전을 확인한 뒤, 저장과 작업 중지를 거쳐 설치하고 다시 시작합니다.','A real release repository or HTTPS latest.json URL is required. Nothing is installed automatically. Choosing Update in the notice downloads the GitHub release installer, checks its size, SHA-256 and version, then saves, stops running work, installs and restarts.')}</p>{validation&&<p className="palette-error" role="alert">{validation}</p>}<div className="button-row"><button data-testid="updates-feed-save" onClick={save}>{t('주소 저장','Save feed')}</button><button data-testid="update-check" disabled={updates.busy||!enabled} onClick={()=>void updates.check(true)}>{updates.busy?t('확인 중…','Checking…'):t('지금 확인','Check now')}</button></div><p data-testid="update-status" role="status">{status?.kind==='available'?t(`새 버전 ${status.latestVersion}`,`New release ${status.latestVersion}`):status?.kind==='current'?t('최신 버전입니다.','You are up to date.'):status?.kind==='disabled'?t('업데이트 확인이 꺼져 있습니다.','Update checks are disabled.'):status?.kind==='unconfigured'?t('릴리스 주소를 먼저 설정하세요.','Configure a release feed first.'):status?.kind==='idle'?t('릴리스 주소가 설정되었습니다. 지금 확인할 수 있습니다.','The feed is configured. You can check now.'):status?.kind==='error'?t('업데이트를 확인할 수 없습니다. 네트워크와 릴리스 주소를 확인하세요.','Could not check for updates. Check your network and release feed.'):t('업데이트 상태를 불러오는 중…','Loading update status…')}</p>{status?.currentVersion&&<p className="muted">{t('현재 버전','Current version')}: {status.currentVersion}</p>}{status?.checkedAt&&<p className="muted">{t('마지막 확인','Last checked')}: {new Date(status.checkedAt*1000).toLocaleString()}</p>}{status?.notes&&<details><summary>{t('릴리스 노트','Release notes')}</summary><p className="release-notes">{status.notes}</p></details>}{status?.error&&<details><summary>{t('확인 오류 상세','Check error details')}</summary><pre className="release-notes">{status.error}</pre></details>}</section>;
}
