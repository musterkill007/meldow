// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { OinkProvider } from 'oink-ui';
import { UpgradeButton, UpgradeDialog, closeUpdateDialog, openUpdateDialog, releaseNotesForLanguage } from './Upgrade';
import type { UpdatePhase, UpdateStatus } from '../api/update';
import { setLanguage } from '../i18n';
const mock=vi.hoisted(()=>({update:vi.fn(),query:vi.fn(),fail:vi.fn(),openUrl:vi.fn(),receive:null as null|((path:string)=>void),status:null as UpdateStatus|null,boot:null as {open_update_failure?:boolean;platform?:string}|null}));
vi.mock('./PackageDrop',async()=>({...await vi.importActual<typeof import('./PackageDrop')>('./PackageDrop'),usePackageDropReceiver:(_platform:string,receive:(path:string)=>void)=>{mock.receive=receive;}}));
vi.mock('../api/client',()=>({api:{update:mock.update},shell:{openUrl:mock.openUrl}}));
vi.mock('../api/store',()=>({agent:{query:mock.query,fail:mock.fail},useAgent:()=>({update:mock.status,boot:mock.boot})}));
const candidate={build:31,version:'0.1.1',size:1,published_at:null,severity:'normal',notes:{en:'Fixes','zh-Hans':'修复'}};
const base:UpdateStatus={current_build:30,version:'0.1.0',checks_enabled:true,phase:'ready',candidate,checked_at:null,next_check:null,deferred_until:null,blockers:[],progress:100,error:null,scope:'user',can_change_policy:true};
beforeEach(()=>{
  setLanguage('en');vi.clearAllMocks();localStorage.clear();
  mock.boot=null;
  Object.defineProperty(window,'matchMedia',{configurable:true,value:()=>({matches:true,addEventListener(){},removeEventListener(){}})});
  vi.stubGlobal('ResizeObserver',class{observe(){}unobserve(){}disconnect(){}});
  mock.status={...base,blockers:['audio','remote_input','locked']};
  mock.query.mockImplementation((_key:string,action:()=>unknown)=>action());mock.update.mockResolvedValue({...base,phase:'quiescing'});mock.openUrl.mockResolvedValue(undefined);
});
afterEach(()=>{cleanup();act(()=>closeUpdateDialog());});
// The main window mounts the dialog once and the title bar shows the indicator.
const mainWindow=()=>render(<OinkProvider defaultMotion="reduced"><div className="win"><UpgradeButton/><UpgradeDialog container={null}/></div></OinkProvider>);
const dialog=()=>screen.queryByRole('dialog');
// Visible label without the aria-hidden copy drawn on the progress fill.
const label=(el:Element)=>{const copy=el.cloneNode(true) as Element;copy.querySelectorAll('[aria-hidden="true"]').forEach(n=>n.remove());return copy.textContent;};
const buttons=()=>within(screen.getByRole('dialog')).getAllByRole('button').map(label);
const fill=(el:Element)=>(el.querySelector('.upgrade-progress') as HTMLElement|null)?.style.getPropertyValue('--upgrade-progress');

it('stays closed until a trigger opens it in the main window',()=>{
  mainWindow();
  expect(dialog()).toBeNull();
  act(()=>openUpdateDialog());
  expect(dialog()?.getAttribute('aria-modal')).toBe('true');
  expect(within(dialog()!).getByText('Update to 0.1.1 (31)')).toBeTruthy();
});

it.each([
  ['0.3.0-inhouse.45','0.3.0'],
  ['0.3.0-inhouse.123abcde','0.3.0'],
  ['0.3.0-beta.1','0.3.0-beta.1'],
])('shows candidate version %s with its separate build number', (version,display)=>{
  mock.status={...base,candidate:{...candidate,version,build:45}};
  mainWindow();act(()=>openUpdateDialog());
  expect(within(dialog()!).getByRole('heading').textContent).toBe(`Update to ${display} (45)`);
});

it.each([
  ['zh-Hans','升级到 0.3.0 (45)'],
  ['en','Update to 0.3.0 (45)'],
])('localizes the version/build title in %s', (language,title)=>{
  setLanguage(language);mock.status={...base,candidate:{...candidate,version:'0.3.0-inhouse.45',build:45}};
  mainWindow();act(()=>openUpdateDialog());
  expect(within(dialog()!).getByRole('heading').textContent).toBe(title);
});

it('clicking Install submits once immediately despite active-sharing observations',async()=>{
  mainWindow();act(()=>openUpdateDialog());
  expect(screen.queryByText('Ready to install')).toBeNull();
  expect(screen.getByText('Installation immediately interrupts input, audio and file sharing, then restarts Meldow.')).toBeTruthy();
  fireEvent.click(screen.getByRole('button',{name:'Restart to update'}));
  await waitFor(()=>expect(mock.update).toHaveBeenCalledExactlyOnceWith({type:'install',expected_build:31}));
  expect(screen.queryByText('Waiting for idle')).toBeNull();
});
it('reopens the update dialog after rollback without another user click',async()=>{
  mock.boot={open_update_failure:true};mock.status={...base,phase:'rolled_back',error:'transaction'};
  mainWindow();
  await waitFor(()=>expect(dialog()).not.toBeNull());
  expect(within(dialog()!).getByRole('status').textContent).toBe('Previous version restored');
});
it('shows an Install rejection as a failed update when native code restores the window',async()=>{
  mock.update.mockRejectedValueOnce(new Error('install rejected'));
  mainWindow();act(()=>openUpdateDialog());
  fireEvent.click(screen.getByRole('button',{name:'Restart to update'}));
  await waitFor(()=>expect(within(dialog()!).getByRole('status').textContent).toBe('Update failed'));
  expect(within(dialog()!).getByRole('alert').textContent).toContain('The update didn’t finish');
});
it('shows a local inspection IPC rejection in the dialog instead of retaining Verifying',async()=>{
  mock.boot={platform:'windows'};mock.status={...base,phase:'verifying',candidate:null};
  mock.update.mockRejectedValueOnce(new Error('connection timed out'));
  mainWindow();act(()=>mock.receive!('C:\\Oink44.msi'));
  await waitFor(()=>expect(within(dialog()!).getByRole('status').textContent).toBe('Update failed'));
  expect(within(dialog()!).getByRole('alert').textContent).toContain('The update didn’t finish');
  expect(buttons()).toEqual(['Close']);expect(mock.fail).not.toHaveBeenCalled();
  act(()=>mock.receive!('C:\\Meldow-new.msi'));
  await waitFor(()=>expect(within(dialog()!).queryByRole('alert')).toBeNull());
  expect(within(dialog()!).getByRole('status').textContent).toBe('Verifying');
});
it('shows the verification deadline as a terminal dialog error',()=>{
  mock.boot={platform:'windows'};mock.status={...base,phase:'failed',candidate:null,error:'verification_timeout'};
  mainWindow();act(()=>openUpdateDialog());
  expect(within(dialog()!).getByRole('alert').textContent).toBe('Package verification timed out. Meldow is still running; please retry.');
  expect(buttons()).toEqual(['Close']);
});

describe('phase content and button labels',()=>{
  // [phase, status text, buttons left to right, extra status fields]
  const cases:[UpdatePhase,string,string[],Partial<UpdateStatus>?][]=[
    ['checking','Checking',['Close'],{candidate:null,progress:null}],
    // Idle says nothing: it does not mean an update is ready, nor that a check ran.
    ['idle','',['Close'],{candidate:null,progress:null,checked_at:1_800_000_000}],
    ['available','Update available',['Cancel','Download update'],{progress:null}],
    ['downloading','Downloading 42%',['Hide','Cancel download'],{progress:42}],
    ['verifying','Verifying',['Hide','Cancel download'],{progress:100}],
    ['ready','',['Cancel','Restart to update']],
    ['quiescing','Preparing update',['Close']],
    ['installing','Installing',['Close']],
    ['awaiting_reboot','Waiting for system restart',['Close']],
    ['installer_busy','Installer is busy',['Close']],
    ['committed','Update installed',['Close']],
    ['rolled_back','Previous version restored',['Close']],
    ['repair_required','Installation repair required',['Close']],
    ['failed','Update failed',['Close'],{error:'limit'}],
  ];
  it.each(cases)('%s',(phase,text,labels,extra)=>{
    mock.status={...base,phase,...extra};
    mainWindow();act(()=>openUpdateDialog());
    if(text)expect(within(dialog()!).getByRole('status').textContent).toBe(text);
    else expect(within(dialog()!).queryByRole('status')).toBeNull();
    expect(buttons()).toEqual(labels);
    expect(new Set(buttons()).size).toBe(labels.length);
    if(mock.status.candidate)expect(within(dialog()!).getByText('Fixes')).toBeTruthy();
    if(phase==='failed')expect(within(dialog()!).getByRole('alert').textContent).toBe('The update didn’t finish. Try again or drop a local installer into the window.');
  });
  describe('a failed download',()=>{
    const failed:UpdateStatus={...base,phase:'failed',error:'network',progress:null};
    const show=(status:UpdateStatus)=>{mock.status=status;const view=mainWindow();act(()=>openUpdateDialog());return (next:UpdateStatus)=>{mock.status=next;view.rerender(<OinkProvider defaultMotion="reduced"><div className="win"><UpgradeButton/><UpgradeDialog container={null}/></div></OinkProvider>);};};
    const commands=()=>mock.update.mock.calls.map(([command])=>command.type);
    const press=async(name:string)=>{await act(async()=>{fireEvent.click(within(dialog()!).getByRole('button',{name}));});};
    beforeEach(()=>{mock.update.mockImplementation(async()=>mock.status);});
    it('says what to do and opens the matching Test release',async()=>{
      show({...failed,candidate:{...candidate,version:'0.4.23-test'}});
      expect(within(dialog()!).getByRole('alert').textContent).toBe('Download failed. Check your network connection and try again, or download the package from the releases page and install it yourself.');
      expect(buttons()).toEqual(['Releases','Close','Retry']);
      await press('Releases');
      expect(mock.openUrl).toHaveBeenCalledWith('https://github.com/musterkill007/meldow/releases/tag/v0.4.23-test');
      expect(mock.update).not.toHaveBeenCalled();
    });
    it.each([null,'0.4.23','0.4.23-test/../latest'])('keeps the fallback on Test releases for %s',async version=>{
      show({...failed,candidate:version?{...candidate,version}:null});
      await press('Releases');
      expect(mock.openUrl).toHaveBeenCalledWith('https://github.com/musterkill007/meldow/releases?q=Test');
    });
    it('a retry checks again and downloads once the update is offered',async()=>{
      const become=show(failed);
      await press('Retry');
      expect(commands()).toEqual(['check']);
      // Sparkle reports the check a moment later; the failure is still shown until then.
      become(failed);
      expect(commands()).toEqual(['check']);
      become({...failed,phase:'checking',error:null});
      expect(commands()).toEqual(['check']);
      await act(async()=>{become({...failed,phase:'available',error:null});});
      expect(commands()).toEqual(['check','download']);
      // The download is asked for once, whatever is reported afterwards.
      await act(async()=>{become({...failed,phase:'downloading',error:null,progress:0});});
      await act(async()=>{become({...failed,phase:'available',error:null});});
      expect(commands()).toEqual(['check','download']);
    });
    it('a retry that fails again downloads nothing and can be repeated',async()=>{
      const become=show(failed);
      await press('Retry');
      become({...failed,phase:'checking',error:null});
      become(failed);
      expect(buttons()).toEqual(['Releases','Close','Retry']);
      // A later offer, such as the daily check, does not start a download by itself.
      await act(async()=>{become({...failed,phase:'available',error:null});});
      expect(commands()).toEqual(['check']);
    });
    it('closing the dialog drops the retry',async()=>{
      const become=show(failed);
      await press('Retry');
      await press('Close');
      await act(async()=>{become({...failed,phase:'available',error:null});});
      expect(commands()).toEqual(['check']);
    });
    it('a failed check without a known update only checks again',async()=>{
      const become=show({...failed,candidate:null});
      expect(within(dialog()!).getByRole('alert').textContent).toBe('Couldn’t check for updates. Check your network connection and try again.');
      expect(buttons()).toEqual(['Releases','Close','Retry']);
      await press('Retry');
      become({...failed,candidate:null,phase:'checking',error:null});
      await act(async()=>{become({...failed,phase:'available',error:null});});
      // The update is shown first: nobody has chosen to download it yet.
      expect(commands()).toEqual(['check']);
      expect(buttons()).toEqual(['Cancel','Download update']);
    });
    it('a failure of a dropped package keeps its own text and offers no retry',()=>{
      show({...failed,candidate:{...candidate,local_package:true}});
      expect(within(dialog()!).getByRole('alert').textContent).toBe('The update didn’t finish. Try again or drop a local installer into the window.');
      expect(buttons()).toEqual(['Close']);
    });
  });
  it('manual builds accept local installers without sending people to the upstream release channel',()=>{
    mock.status={...base,phase:'disabled',candidate:null,progress:null};
    mainWindow();act(()=>openUpdateDialog());
    expect(within(dialog()!).getByText('Drag the Meldow installer for this computer into the main window. Check the version before installing.')).toBeTruthy();
    expect(buttons()).toEqual(['Close']);
    expect(mock.openUrl).not.toHaveBeenCalled();
  });
});

it('Hide leaves the download running and Cancel download aborts it',async()=>{
  mock.status={...base,phase:'downloading',progress:42};
  mainWindow();act(()=>openUpdateDialog());
  fireEvent.click(screen.getByRole('button',{name:'Hide'}));
  await waitFor(()=>expect(dialog()).toBeNull());
  expect(mock.update).not.toHaveBeenCalled();
  // The title-bar progress indicator reopens the dialog.
  fireEvent.click(screen.getByRole('button',{name:'Downloading 42%'}));
  fireEvent.click(within(dialog()!).getByRole('button',{name:'Cancel download'}));
  await waitFor(()=>expect(mock.update).toHaveBeenCalledExactlyOnceWith({type:'cancel'}));
});

it('the title-bar pill downloads directly when available and opens the dialog when ready',async()=>{
  mock.status={...base,phase:'available',progress:null};
  const view=mainWindow();
  fireEvent.click(screen.getByRole('button',{name:'Update to 0.1.1 (31)'}));
  await waitFor(()=>expect(mock.update).toHaveBeenCalledExactlyOnceWith({type:'download'}));
  expect(dialog()).toBeNull();
  mock.status={...base,phase:'ready'};
  view.rerender(<OinkProvider defaultMotion="reduced"><div className="win"><UpgradeButton/><UpgradeDialog container={null}/></div></OinkProvider>);
  fireEvent.click(screen.getByRole('button',{name:'Complete update'}));
  expect(dialog()).toBeTruthy();
});

it('Esc closes without a command and focus returns to the trigger',async()=>{
  mainWindow();
  const trigger=screen.getByRole('button',{name:'Complete update'});
  trigger.focus();fireEvent.click(trigger);
  await waitFor(()=>expect(dialog()?.contains(document.activeElement)).toBe(true));
  fireEvent.keyDown(document.activeElement!,{key:'Escape'});
  await waitFor(()=>expect(dialog()).toBeNull());
  expect(mock.update).not.toHaveBeenCalled();
  await waitFor(()=>expect(document.activeElement).toBe(trigger));
});

describe('a new version without a click',()=>{
  const newer={...candidate,build:32,version:'0.1.2'};
  /** Opens the main window with this status; the backend then reports others. */
  const openWindow=(status:Partial<UpdateStatus>,covered=false)=>{
    const tree=(covered:boolean)=><OinkProvider defaultMotion="reduced"><div className="win"><UpgradeButton/><UpgradeDialog container={null} covered={covered}/></div></OinkProvider>;
    mock.status={...base,progress:null,...status};
    const view=render(tree(covered));
    return {
      become:(next:Partial<UpdateStatus>)=>act(()=>{mock.status={...mock.status!,...next};view.rerender(tree(covered));}),
      uncover:()=>act(()=>view.rerender(tree(false))),
      close:()=>{act(()=>closeUpdateDialog());view.unmount();},
    };
  };
  const commands=()=>mock.update.mock.calls.map(([command])=>command.type);
  const title=()=>within(dialog()!).getByRole('heading').textContent;
  const hide=(hidden:boolean)=>{vi.spyOn(document,'hidden','get').mockReturnValue(hidden);act(()=>{document.dispatchEvent(new Event('visibilitychange'));});};
  beforeEach(()=>{mock.boot={};});
  afterEach(()=>{vi.restoreAllMocks();});

  it('checks when the window opens and opens the dialog once for each version',async()=>{
    const first=openWindow({phase:'idle',candidate:null});
    expect(commands()).toEqual(['check']);
    first.become({phase:'checking'});
    expect(dialog()).toBeNull();
    first.become({phase:'available',candidate});
    expect(title()).toBe('Update to 0.1.1 (31)');
    fireEvent.click(within(dialog()!).getByRole('button',{name:'Cancel'}));
    await waitFor(()=>expect(dialog()).toBeNull());
    // The daily check finds the same version again, then a newer one.
    first.become({phase:'checking'});first.become({phase:'available'});
    expect(dialog()).toBeNull();
    first.become({phase:'available',candidate:newer});
    expect(title()).toBe('Update to 0.1.2 (32)');
    first.close();
    const second=openWindow({phase:'available',candidate:newer});
    second.become({phase:'checking'});second.become({phase:'available'});
    expect(dialog()).toBeNull();
    // One check for each window, and no download that nobody chose.
    expect(commands()).toEqual(['check','check']);
  });
  it('waits for that check before it names a version found earlier',()=>{
    const window=openWindow({phase:'available',candidate});
    expect(commands()).toEqual(['check']);
    expect(dialog()).toBeNull();
    window.become({phase:'checking'});
    window.become({phase:'available',candidate:newer});
    expect(title()).toBe('Update to 0.1.2 (32)');
  });
  it.each<[string,Partial<UpdateStatus>,boolean?]>([
    ['a running check',{phase:'checking',candidate:null}],
    ['a download',{phase:'downloading',progress:42}],
    ['a package that waits for a restart',{phase:'ready'}],
    ['a running installation',{phase:'installing'}],
    ['the report of a failed installation',{phase:'failed',error:'transaction'},true],
    ['automatic checks that are switched off',{phase:'idle',candidate:null,checks_enabled:false}],
    ['a build without online updates',{phase:'disabled',candidate:null,checks_enabled:false}],
  ])('leaves %s alone when the window opens',(_,status,failure)=>{
    mock.boot={open_update_failure:failure};
    openWindow(status);
    expect(commands()).toEqual([]);
  });
  it('checks as soon as the computer is online',()=>{
    const online=vi.spyOn(navigator,'onLine','get').mockReturnValue(false);
    openWindow({phase:'idle',candidate:null});
    expect(commands()).toEqual([]);
    online.mockReturnValue(true);
    act(()=>{window.dispatchEvent(new Event('online'));});
    expect(commands()).toEqual(['check']);
  });
  it('opens the dialog only once it can be seen',()=>{
    hide(true);
    const view=openWindow({phase:'checking',candidate:null},true);
    view.become({phase:'available',candidate});
    expect(dialog()).toBeNull();
    hide(false);
    expect(dialog()).toBeNull();
    view.uncover();
    expect(title()).toBe('Update to 0.1.1 (31)');
  });
  it('never opens by itself for a dropped package or a version it cannot remember',()=>{
    const view=openWindow({phase:'checking',candidate:null});
    view.become({phase:'available',candidate:{...candidate,local_package:true}});
    expect(dialog()).toBeNull();
    vi.spyOn(Storage.prototype,'setItem').mockImplementation(()=>{throw new Error('storage is off');});
    view.become({phase:'available',candidate});
    expect(dialog()).toBeNull();
    expect(screen.getByRole('button',{name:'Update to 0.1.1 (31)'})).toBeTruthy();
  });
  it('says nothing about a check that failed on opening',async()=>{
    mock.update.mockRejectedValue(new Error('offline'));
    const view=openWindow({phase:'idle',candidate:null});
    await act(async()=>{});
    view.become({phase:'failed',error:'network'});
    expect(commands()).toEqual(['check']);
    expect(dialog()).toBeNull();
    expect(mock.fail).not.toHaveBeenCalled();
    expect(screen.queryByRole('alert')).toBeNull();
  });
});

describe('progress',()=>{
  const titleBar=()=>document.querySelector('.upgrade--bar')!;
  it('the title-bar indicator shows the percentage, then Verifying with a full bar',()=>{
    mock.status={...base,phase:'downloading',progress:42.4};
    const view=mainWindow();
    expect(label(titleBar())).toBe('42%');
    expect(fill(titleBar())).toBe('42%');
    expect(titleBar().getAttribute('aria-label')).toBe('Downloading 42%');
    // Sparkle restarts its progress at zero for verification (extraction).
    for(const progress of [0,37,100]){
      mock.status={...base,phase:'verifying',progress};
      view.rerender(<OinkProvider defaultMotion="reduced"><div className="win"><UpgradeButton/><UpgradeDialog container={null}/></div></OinkProvider>);
      expect(label(titleBar())).toBe('Verifying');
      expect(fill(titleBar())).toBe('100%');
      expect(titleBar().getAttribute('aria-label')).toBe('Verifying');
    }
  });
  it('the dialog says how far the download is, and gives no number before the backend reports one',()=>{
    mock.status={...base,phase:'downloading',progress:null};
    const view=mainWindow();act(()=>openUpdateDialog());
    const status=()=>within(dialog()!).getByRole('status').textContent;
    expect(status()).toBe('Downloading');
    for(const [progress,text] of [[0,'Downloading 0%'],[42.4,'Downloading 42%'],[100,'Downloading 100%']] as const){
      mock.status={...base,phase:'downloading',progress};
      view.rerender(<OinkProvider defaultMotion="reduced"><div className="win"><UpgradeButton/><UpgradeDialog container={null}/></div></OinkProvider>);
      expect(status()).toBe(text);
    }
  });
  it('the Cancel download button background follows the download and stays full while verifying',()=>{
    mock.status={...base,phase:'downloading',progress:42};
    const view=mainWindow();act(()=>openUpdateDialog());
    const cancel=()=>within(dialog()!).getByRole('button',{name:'Cancel download'});
    expect(fill(cancel())).toBe('42%');
    expect(cancel().querySelector('.upgrade-progress')?.textContent).toBe('Cancel download');
    mock.status={...base,phase:'verifying',progress:5};
    view.rerender(<OinkProvider defaultMotion="reduced"><div className="win"><UpgradeButton/><UpgradeDialog container={null}/></div></OinkProvider>);
    expect(fill(cancel())).toBe('100%');
    expect(within(dialog()!).queryAllByRole('progressbar')).toHaveLength(0);
  });
});

it('selects exact, parent and future update-note languages with English fallback',()=>{
  const notes={en:'English','zh-Hans':'中文',fr:'Français',es:'Español','es-MX':'México',zh:'中文基础'};
  for(const [language,expected] of [['fr-FR','Français'],['FR-ca','Français'],['zh-Hans','中文'],['es-MX','México'],['es-AR','Español'],['zh-Hant-TW','中文基础'],['de-DE','English']])
    expect(releaseNotesForLanguage(notes,language)).toBe(expected);
});

it('renders the checked candidate notes in the language of the interface',()=>{
  setLanguage('zh-Hans');mainWindow();act(()=>openUpdateDialog());
  expect(within(screen.getByRole('dialog')).getByText('修复')).toBeTruthy();
  expect(within(screen.getByRole('dialog')).queryByText('Fixes')).toBeNull();
});

for (const phase of ['idle','ready'] as const) {
  it(`retains a relaunched failed-install dialog while service status is ${phase}`,()=>{
    mock.boot={open_update_failure:true};mock.status={...base,phase,error:null};
    mainWindow();
    expect(within(screen.getByRole('dialog')).queryByText('Update failed')).toBeTruthy();
    expect(screen.getByRole('alert')).toBeTruthy();
  });
}

it('consumes a restored failure when dismissed so a later candidate can become Ready',()=>{
  mock.boot={open_update_failure:true};mock.status={...base,phase:'idle',error:null};
  const view=mainWindow();
  expect(within(screen.getByRole('dialog')).getByText('Update failed')).toBeTruthy();
  fireEvent.click(within(screen.getByRole('dialog')).getByRole('button',{name:'Close'}));
  mock.status={...base,phase:'ready'};
  view.rerender(<OinkProvider defaultMotion="reduced"><div className="win"><UpgradeButton/><UpgradeDialog container={null}/></div></OinkProvider>);
  fireEvent.click(screen.getByRole('button',{name:'Complete update'}));
  expect(within(screen.getByRole('dialog')).queryByText('Update failed')).toBeNull();
  expect(within(screen.getByRole('dialog')).getByText('Update to 0.1.1 (31)')).toBeTruthy();
});

// Native URLs, received File Provider paths and materialized promises all use
// this same path selection. Unrelated files never request an updater command.
it('selects exactly one local or received installer path', async()=>{
  const {localPackagePath}=await import('./Upgrade');
  expect(localPackagePath(['/received/Meldow.DMG'])).toBe('/received/Meldow.DMG');
  expect(localPackagePath(['C:\\received\\Meldow.msi'])).toBe('C:\\received\\Meldow.msi');
  expect(localPackagePath(['/received/Meldow.zip'])).toBeNull();
  expect(localPackagePath(['/one.dmg','/two.dmg'])).toBeNull();
});
it.each(['package_unavailable','wrong_product','wrong_architecture','downgrade','corrupt_package','signature','not_notarized','not_writable','elevation'] as const)('shows a specific local package error for %s',async error=>{
  mock.status={...base,phase:'failed',error};
  openUpdateDialog();render(<UpgradeDialog container={document.body}/>);
  expect(screen.getByRole('alert').textContent).not.toContain('Unable to complete');
  expect(screen.getByRole('alert').textContent?.length).toBeGreaterThan(10);
});

it('uses the same ready dialog and notes for a restored local candidate',()=>{
  mock.boot={platform:'windows'};
  mock.status={...base,phase:'ready',candidate:{...base.candidate!,local_package:true}};
  openUpdateDialog();render(<UpgradeDialog container={document.body}/>);
  expect(screen.getByRole('dialog').textContent).toContain('Update to 0.1.1 (31)');
  expect(screen.getByText('Fixes')).toBeTruthy();
  expect(screen.queryByText(/Windows requests administrator/)).toBeNull();
  expect(screen.getByText(/Meldow cannot authenticate this local Windows package/)).toBeTruthy();
});
it('does not offer download cancellation after a local install was authorized',()=>{
  mock.status={...base,phase:'verifying',candidate:{...base.candidate!,local_package:true}};
  openUpdateDialog();render(<UpgradeDialog container={document.body}/>);
  expect(screen.queryByRole('button',{name:'Cancel download'})).toBeNull();
});

it('discards a local confirmation when canceled without requesting installation',async()=>{
  mock.status={...base,phase:'ready',candidate:{...base.candidate!,local_package:true}};
  openUpdateDialog();render(<UpgradeDialog container={document.body}/>);
  fireEvent.click(screen.getByRole('button',{name:'Cancel'}));
  await waitFor(()=>expect(mock.update).toHaveBeenCalledExactlyOnceWith({type:'cancel'}));
  await waitFor(()=>expect(screen.queryByRole('dialog')).toBeNull());
});

it('omits the notes list for a legacy local package',()=>{
  mock.status={...base,candidate:{...candidate,local_package:true,notes:null}};
  mainWindow();act(()=>openUpdateDialog());
  expect(within(screen.getByRole('dialog')).queryByRole('list')).toBeNull();
});

it.each(['idle','committed','disabled'] as const)('does not advertise a retained candidate in %s', phase => {
  mock.status={...base,current_build:candidate.build,phase,candidate:{...candidate,local_package:true}};
  const {container}=mainWindow();
  expect(container.querySelector('.upgrade')).toBeNull();
});

it.each(['policy','storage','not_configured','transaction','busy'] as const)('shows the typed %s refusal from the install IPC', async reason=>{
  const {ApiFailure}=await import('../api/transport');
  mock.status={...base,candidate:{...candidate,local_package:true}};
  mock.update.mockRejectedValueOnce(new ApiFailure({code:'update_failed',update_error:reason,problem:{code:'state_conflict',unknownCode:null,nativeCode:null,retryAfterMs:null}}));
  mainWindow();act(()=>openUpdateDialog());
  fireEvent.click(screen.getByRole('button',{name:'Restart to update'}));
  await waitFor(()=>expect(within(dialog()!).getByRole('status').textContent).toBe('Update failed'));
  const text=within(dialog()!).getByRole('alert').textContent;
  expect(text).not.toContain('The update didn’t finish');
  expect(text).not.toContain('Backend service failed');
  expect(mock.update).toHaveBeenCalledExactlyOnceWith({type:'install',expected_build:candidate.build});
  expect(mock.fail).not.toHaveBeenCalled();
});

it('a pointer click inside the local Ready dialog sends Install without dismissing or canceling',async()=>{
  mock.status={...base,candidate:{...candidate,build:65,local_package:true}};
  let reject!:(error:Error)=>void;
  mock.update.mockImplementationOnce(()=>new Promise((_resolve,fail)=>{reject=fail;}));
  const host=document.createElement('div');host.className='win';document.body.appendChild(host);
  openUpdateDialog();const view=render(<UpgradeDialog container={host}/>);
  const button=within(host).getByRole('button',{name:'Restart to update'});
  fireEvent.pointerDown(button,{button:0,pointerType:'mouse'});fireEvent.mouseDown(button,{button:0});
  fireEvent.pointerUp(button,{button:0,pointerType:'mouse'});fireEvent.mouseUp(button,{button:0});fireEvent.click(button);
  await waitFor(()=>expect(mock.update).toHaveBeenCalledExactlyOnceWith({type:'install',expected_build:65}));
  expect(within(host).getByRole('dialog')).toBeTruthy();
  await act(async()=>reject(new Error('native install refusal')));
  expect(mock.update).toHaveBeenCalledTimes(1);
  expect(within(host).getByRole('status').textContent).toBe('Update failed');
  expect(mock.fail).not.toHaveBeenCalled();view.unmount();host.remove();
});
