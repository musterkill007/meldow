import { useEffect, useRef, useState, useSyncExternalStore } from 'react';
import { Button, Dialog, Icon, Tooltip, toast } from 'oink-ui';
import type { DialogProps } from 'oink-ui';
import { usePackageDrag, usePackageDropReceiver } from './PackageDrop';
import { ProgressFill } from './ProgressFill';
export { localPackagePath } from './PackageDrop';
import { api, shell } from '../api/client';
import { ApiFailure } from '../api/transport';
import { problemText } from '../i18n';
import { agent, useAgent } from '../api/store';
import type { UpdateCommand, UpdatePhase, UpdateBlocker, UpdateError, UpdateStatus } from '../api/update';
import { tr, useLanguage } from '../i18n';
import type { MessageKey } from '../i18n';
/** Same lookup as ReleaseNotes: exact tag, parent tags, then English. */
export function releaseNotesForLanguage(notes:Record<string,string>&{en:string},language:string):string {
  let tag=language.replaceAll('_','-').toLowerCase();
  for(;;) {
    const key=Object.keys(notes).find(key=>key.toLowerCase()===tag);
    if(key!==undefined)return notes[key];
    const dash=tag.lastIndexOf('-');if(dash<0)break;tag=tag.slice(0,dash);
  }
  return notes.en;
}
export function updatePhaseText(phase:Exclude<UpdatePhase,'idle'>):string {
  const text:Record<Exclude<UpdatePhase,'idle'>,MessageKey>={disabled:'手动更新',checking:'正在检查',available:'有可用更新',downloading:'正在下载',verifying:'正在验证',ready:'准备安装',quiescing:'正在准备更新',installing:'正在安装',awaiting_reboot:'等待系统重启',installer_busy:'安装程序正在运行',committed:'更新已安装',rolled_back:'已恢复到先前版本',repair_required:'需要修复安装',failed:'更新失败'};
  return tr(text[phase]??'更新状态未知');
}
function blockerText(blocker:UpdateBlocker) {
  const words:Record<UpdateBlocker,MessageKey>={drag:'拖放',promise:'文件准备',file_provider:'文件提供服务',clipboard_bulk:'文件传输',remote_input:'远程输入',held_input:'按键尚未释放',router_transition:'指针切换',audio:'音频播放',microphone:'音频采集',configuration:'设置保存',arrangement:'屏幕排列',locked:'设备已锁定',suspended:'设备已休眠',session_changed:'会话已变化',owner_missing:'后台未就绪',consent:'等待确认',integration_unavailable:'系统集成不可用'};
  return tr(words[blocker]??'等待中的操作');
}

// The main window mounts one update dialog; the title-bar indicator and
// Settings → Check for updates open it.
let dialogOpen=false;
const listeners=new Set<()=>void>();
function setDialogOpen(open:boolean) {
  if(dialogOpen===open)return;
  dialogOpen=open;
  for(const listener of listeners)listener();
}
export const openUpdateDialog=()=>setDialogOpen(true);
export const closeUpdateDialog=()=>setDialogOpen(false);
const subscribe=(listener:()=>void)=>{listeners.add(listener);return()=>{listeners.delete(listener);};};
const useDialogOpen=()=>useSyncExternalStore(subscribe,()=>dialogOpen);
const on=(target:EventTarget,...events:string[])=>(listener:()=>void)=>{for(const event of events)target.addEventListener(event,listener);return()=>{for(const event of events)target.removeEventListener(event,listener);};};
const onVisibility=on(document,'visibilitychange'),onNetwork=on(window,'online','offline');
const useWindowVisible=()=>useSyncExternalStore(onVisibility,()=>!document.hidden);
const useOnline=()=>useSyncExternalStore(onNetwork,()=>navigator.onLine);

// The build whose dialog has opened by itself, remembered across restarts. A
// build that cannot be remembered stays with the title-bar indicator: its
// dialog would come back with every window.
const promptedKey='meldow:update-prompted';
function firstPrompt(build:number):boolean {
  try {
    if(localStorage.getItem(promptedKey)===String(build))return false;
    localStorage.setItem(promptedKey,String(build));
    return true;
  } catch { return false; }
}

function useUpdateCommand() {
  const [pending,setPending]=useState(false);
  const [failed,setFailed]=useState(false);
  const [reason,setReason]=useState<string|null>(null);
  const send=async(command:UpdateCommand)=>{setPending(true);setFailed(false);setReason(null);try{await agent.query('update',()=>api.update(command));}catch(error){
    if(command.type==='install'||command.type==='open_local'){setFailed(true);setReason(error instanceof ApiFailure?error.updateError??error.problem.code:null);}
    else toast.danger({title:error instanceof ApiFailure&&error.updateError&&localErrors[error.updateError]?tr(localErrors[error.updateError]!):problemText(error instanceof ApiFailure?error.problem.code:'backend_failed')});
  }finally{setPending(false);}};
  return {pending,send,failed,reason};
}
const inProgress=(phase:UpdatePhase|undefined)=>phase==='downloading'||phase==='verifying';
/** Nothing is being downloaded, waiting or installed that a check would take away. */
const replaceable=(phase:UpdatePhase)=>['idle','available','committed','rolled_back','failed'].includes(phase);
const dialogTitle=(candidate:UpdateStatus['candidate']|undefined)=>candidate?tr('升级到 {0} ({1})', candidate.version.replace(/-inhouse\.(?:[0-9a-f]{8}|[0-9]+)$/,''), candidate.build):tr('更新 Meldow');

// Verification (Sparkle extraction) reports its own progress from zero; the
// download is complete by then, so the bar stays full until Ready.
const shownProgress=(phase:UpdatePhase|undefined,progress:number|null|undefined)=>phase==='verifying'?100:Math.max(0,Math.min(100,Math.round(progress??0)));
/** The status line of a running download. It carries the percentage once the
 *  backend has reported one, so the dialog says how far the download is. */
const downloadText=(progress:number|null|undefined)=>progress==null?updatePhaseText('downloading'):`${updatePhaseText('downloading')} ${shownProgress('downloading',progress)}%`;

/** Title-bar indicator: an Update pill, or the download progress, which reopens the dialog. */
export function UpgradeButton() {
  const {update}=useAgent();const {send}=useUpdateCommand();
  const progress=inProgress(update?.phase);
  const ready=update?.phase==='ready';
  const title=dialogTitle(update?.candidate);
  const shown=shownProgress(update?.phase,update?.progress);
  const progressText=update?.phase==='verifying'?updatePhaseText('verifying'):`${updatePhaseText('downloading')} ${shown}%`;
  // A retained candidate describes the previous transaction too; idle and
  // committed states do not advertise another update.
  if (!update?.candidate || ['disabled', 'idle', 'committed'].includes(update.phase)) return null;
  return <Tooltip interactive={false} placement="bottom" content={progress?progressText:ready?tr('完成升级'):title}>
    {progress?<button type="button" className="upgrade upgrade--bar" aria-label={progressText} onClick={openUpdateDialog}><ProgressFill value={shown}>{update?.phase==='verifying'?tr('校验中'):`${shown}%`}</ProgressFill></button>:<Button variant="accent" size="sm" className="upgrade upgrade--pill" aria-label={ready?tr('完成升级'):title} onClick={()=>{if(update?.phase==='available')void send({type:'download'});else openUpdateDialog();}}>{ready?<Icon name="check"/>:tr('更新')}</Button>}
  </Tooltip>;
}

const localErrors:Partial<Record<UpdateError,MessageKey>>={
  policy:'安装包确认已失效。请重新拖入安装包并重试。',
  transaction:'另一更新正在进行，或更新事务已失效。请重新确认后重试。',
  storage:'无法保存更新状态。请检查磁盘空间和写入权限。',
  not_configured:'此版本未启用在线更新，请将本地安装包拖入主窗口。',
  metadata:'更新请求或安装包元数据无效。请重新拖入安装包。',
  busy:'无法准备安装。请确认系统集成可用且没有其他安装程序运行，然后重试。',
  wrong_product:'此安装包不是 Meldow。',wrong_architecture:'此安装包不支持这台设备的架构。',downgrade:'无法降级。请使用相同或更新的版本和构建。',
  package_unavailable:'无法读取或下载此安装包。请检查源设备和文件提供服务是否可用。',
  verification_timeout:'安装包验证超时。Meldow 仍在运行，请重试。',
  corrupt_package:'安装包已损坏或不完整。',signature:'安装包签名无效或签名者不受信任。',not_notarized:'此 Mac 应用尚未通过 Apple 公证。',
  not_writable:'无法在无本机授权的情况下替换此位置的 Meldow。',elevation:'管理员授权已取消或失败，Meldow 仍在运行。',
};

// A download that fails inside Meldow can still succeed in a browser, which
// uses the person's own network settings. GitHub's latest link skips Test releases.
const RELEASES='https://github.com/musterkill007/meldow/releases';
function openReleases(version?:string) {
  const page=version&&/^\d+\.\d+\.\d+-test$/.test(version)?`/tag/v${version}`:'?q=Test';
  void shell.openUrl(RELEASES+page).catch(()=>agent.fail('unavailable'));
}

/** The update flow as a modal inside the main window. While the window is `covered`, the dialog does not open by itself. */
export function UpgradeDialog({container,covered=false}:{container:HTMLElement|null;covered?:boolean}) {
  const {update,boot}=useAgent();const language=useLanguage();const open=useDialogOpen();const {pending,send:command,failed:rejected,reason}=useUpdateCommand();
  const [restoredFailure,setRestoredFailure]=useState(false);
  const [localFile,setLocalFile]=useState(false);
  const dragging=usePackageDrag();
  usePackageDropReceiver(boot?.platform==='windows'?'win':'mac',path=>{
    setLocalFile(true);setRestoredFailure(false);openUpdateDialog();
    void command({type:'open_local',path});
  });
  useEffect(()=>{if(update?.candidate?.local_package===false)setLocalFile(false);},[update?.candidate]);
  const localPackage=localFile||update?.candidate?.local_package===true;
  const failed=rejected||restoredFailure&&(!update||update.phase==='idle'||update.phase==='ready');
  const send=(value:UpdateCommand)=>{setRestoredFailure(false);return command(value);};
  // The feed could not be read or the package not downloaded. Neither backend
  // can download again from here: Sparkle has ended its session, and the
  // Windows service may hold a manifest that is no longer fresh. So a retry
  // checks again, and downloads once that check offers the update the person
  // had already chosen. Without a known update it only checks.
  const networkFailure=!failed&&!localPackage&&update?.phase==='failed'&&update.error==='network';
  const [retry,setRetry]=useState<'no'|'asked'|'checking'>('no');
  useEffect(()=>{
    if(retry==='no')return;
    if(update?.phase==='available'){setRetry('no');void send({type:'download'});}
    else if(update?.phase==='checking')setRetry('checking');
    else if(retry==='checking'||update?.phase!=='failed')setRetry('no');
  },[retry,update?.phase]);
  const discardLocal=()=>{
    if(localPackage&&(update?.phase==='ready'||update?.phase==='failed')) {setLocalFile(false);void send({type:'cancel'});}
  };
  const dismissDialog=()=>{discardLocal();setRestoredFailure(false);setRetry('no');closeUpdateDialog();};
  const changeOpen=(value:boolean)=>{if(!value){discardLocal();setRestoredFailure(false);setRetry('no');}setDialogOpen(value);};
  useEffect(()=>{if(boot?.open_update_failure){setRestoredFailure(true);openUpdateDialog();}},[boot?.open_update_failure]);
  // The backend checks once a day. Opening the main window, which loads this
  // page anew, checks as well: a newer version may have replaced the one that
  // was found. Nobody asked for this check, so its failure is not announced,
  // and it leaves the report of a failed installation alone. A new version
  // then opens the dialog by itself, once and only where it can be seen.
  const visible=useWindowVisible(),online=useOnline();
  const checkedOnOpen=useRef<UpdateStatus|null>(null);
  useEffect(()=>{
    if(!boot||!update)return;
    if(!checkedOnOpen.current&&online&&update.checks_enabled){
      checkedOnOpen.current=update;
      if(replaceable(update.phase)&&!boot.open_update_failure)void agent.query('update',()=>api.update({type:'check'})).catch(()=>{});
    }
    const build=update.phase==='available'&&!localPackage?update.candidate?.build:undefined;
    if(build!==undefined&&update!==checkedOnOpen.current&&visible&&!covered&&firstPrompt(build))openUpdateDialog();
  },[boot,update,online,visible,covered,localPackage]);
  const manual=update?.phase==='disabled';
  const progress=inProgress(update?.phase)&&!failed;
  const ready=update?.phase==='ready';
  const action=failed||manual?null:networkFailure?<Button variant="accent" loading={pending||retry!=='no'} onClick={()=>{setRetry(update?.candidate?'asked':'no');void send({type:'check'});}}>{tr('重试')}</Button>
    :update?.phase==='available'?<Button variant="accent" loading={pending} onClick={()=>{void send({type:'download'});}}>{tr('下载更新')}</Button>
    :ready&&update.candidate?<Button variant="accent" loading={pending} onClick={()=>{void send({type:'install',expected_build:update.candidate!.build});}}>{tr('重启升级')}</Button>
    :progress&&!localPackage?<Button loading={pending} onClick={()=>{void send({type:'cancel'});}}><ProgressFill value={shownProgress(update?.phase,update?.progress)}>{tr('取消下载')}</ProgressFill></Button>:null;
  // Closing a local confirmation discards its private staged copy. A running
  // feed download continues in the background (the title-bar indicator reopens the dialog), so it reads
  // Hide next to Cancel download; without an action there is nothing to cancel.
  // A failure is closed, not cancelled: its only action tries again.
  const dismiss=progress?tr('隐藏'):action&&!networkFailure?tr('取消'):tr('关闭');
  return <Dialog {...({contained:true} as Partial<DialogProps>)} open={open&&!dragging} onOpenChange={changeOpen} container={container} size={400} title={dialogTitle(update?.candidate)} actions={<>
    {networkFailure&&<Button variant="ghost" leading={<Icon name="external"/>} onClick={()=>openReleases(update?.candidate?.version)}>{tr('发布页')}</Button>}
    <Button onClick={dismissDialog}>{dismiss}</Button>
    {action}
  </>}>
    {/* Idle has no status line: it neither means an update is ready nor that a check ran. */}
    {failed?<p role="status">{updatePhaseText('failed')}</p>:manual?<p>{tr('将本机适用的 Meldow 安装包拖入主窗口，核对版本后再安装。')}</p>:!update?<p role="status">{tr('正在读取…')}</p>:update.phase!=='idle'&&update.phase!=='ready'&&<p role="status">{update.phase==='downloading'?downloadText(update.progress):updatePhaseText(update.phase)}</p>}
    {!!update?.blockers.length&&<ul>{update.blockers.map(b=><li key={b}>{blockerText(b)}</li>)}</ul>}
    {(failed||update?.error&&update.error!=='not_configured')&&<p role="alert">{networkFailure?tr(update.candidate?'下载失败。请检查网络连接后重试，或前往发布页下载安装包后手动安装。':'检查更新失败。请检查网络连接后重试。'):reason&&!localErrors[reason as UpdateError]?problemText(reason):tr(localErrors[(reason??update?.error) as UpdateError]||'更新未完成，请重试或拖入本地安装包。')}</p>}
    {update?.candidate?.notes&&<ul className="upgrade-notes">{releaseNotesForLanguage(update.candidate.notes,language).split('\n').filter(line=>line.trim()).map((line,i)=><li key={i}>{line}</li>)}</ul>}
    {localPackage&&ready&&boot?.platform==='windows'&&<p>{tr('Meldow 无法验证此本地 Windows 安装包的发布者。请仅在信任此文件时继续。')}</p>}
    {ready&&<p>{tr('安装会立即中断输入、音频和文件共享，并重启 Meldow。')}</p>}
  </Dialog>;
}
