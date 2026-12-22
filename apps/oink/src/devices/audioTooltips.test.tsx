// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, beforeAll, expect, it, vi } from 'vitest';
import { OinkProvider } from 'oink-ui';
import { DeviceItem, audioTooltip } from './DeviceList';
import { setLanguage } from '../i18n';
import type { Device } from './types';

const base:Device={id:'peer',name:'Peer',os:'win',group:'online',ip:'',port:0,latency:1,lastSeen:null,cursor:'remote',screen:'shared',mouse:'shared',keyboard:'shared',clipboard:'shared',gameMode:null,speaker:{mode:'unused',volume:70,muted:false}};
const source={captureActive:true,consumerActive:true,receivingActive:true,mode:'source',volume:100,muted:false,permissionGranted:true,virtualReady:true,canSetVolume:true} as const;
const copy={
  receiveOther:['Receive the group’s shared microphone','接收组内共享的麦克风'],
  shareThis:['Share this device’s microphone','共享此设备的麦克风'],
  stopSend:['Stop sharing','停止共享'],
  stopReceive:['Stop receiving','停止接收'],
  switchSend:['Switch to sending','改为发送'],
  send:['Microphone: Sending','麦克风：发送'],
  receiving:['Microphone: Receiving','麦克风：接收'],
  micLocal:['Microphone: Local','麦克风：本地'],
  local:['Speaker: Local','扬声器：本地'],
  forward:['Speaker: Sending audio to Studio','扬声器：声音转发至「Studio」'],
  noExit:['Speaker: Unavailable (no group output)','扬声器：不可用，未设置音频出口'],
  exit:['Speaker: Group audio output','扬声器：设备组音频出口'],
  unknown:['Speaker: Unavailable (Status unknown)','扬声器：不可用，状态未知'],
  source:['Sharing microphone','共享麦克风'],
  sourceMuted:['Sharing microphone, muted','共享麦克风，已静音'],
  receiver:['Receiving microphone','接收麦克风'],
  muted:['Microphone muted','麦克风已静音'],
  idle:['Waiting for a shared microphone','等待共享麦克风'],
  unavailable:['Unavailable; install the virtual microphone','不可用，请安装虚拟麦克风'],
  toLocal:['Stop sharing','停止共享'],
  toForward:['Send audio to Studio','将声音转发至「Studio」'],
  toExit:['Set as group audio output','设为设备组音频出口'],
  mute:['Mute','静音'],
  unmute:['Unmute','取消静音'],
  share:['Share microphone','共享此麦克风'],
  receive:['Receive and unmute','接收并取消静音'],
  settings:['Open Audio settings','前往音频设置'],
  select:['Select device','选中设备'],
};
type Key=keyof typeof copy;
const cases:{name:string;kind:'speaker'|'microphone';device:Device;exit:string|null;state:Key;click:Key;double:Key|null}[]=[];
// The first line names only the state: mute, activity and waiting details stay out of it.
for(const muted of [false,true]){
  cases.push({name:'speaker local '+muted,kind:'speaker',device:{...base,speaker:{...base.speaker,localOutput:{volume:50,muted}}},exit:'Studio',state:'local',click:'toForward',double:'toExit'});
  cases.push({name:'speaker exit '+muted,kind:'speaker',device:{...base,speaker:{...base.speaker,mode:'exit',muted}},exit:'Peer',state:'exit',click:muted?'unmute':'mute',double:'toLocal'});
  for(const exit of ['Studio',null])cases.push({name:'speaker forwarding '+muted+' '+exit,kind:'speaker',device:{...base,speaker:{...base.speaker,mode:'forwarding',muted}},exit,state:exit?'forward':'noExit',click:muted?'unmute':'mute',double:'toLocal'});
  cases.push({name:'microphone source '+muted,kind:'microphone',device:{...base,microphone:{...source,muted}},exit:null,state:'send',click:muted?'unmute':'mute',double:'stopSend'});
}
cases.push({name:'speaker forwarding paused',kind:'speaker',device:{...base,speaker:{...base.speaker,mode:'forwarding',activity:'paused'}},exit:'Studio',state:'forward',click:'mute',double:'toLocal'});
cases.push({name:'microphone source waiting for a receiver',kind:'microphone',device:{...base,microphone:{...source,captureActive:false}},exit:null,state:'send',click:'mute',double:'stopSend'});
for(const mode of ['unknown','fault'] as const)cases.push({name:'speaker '+mode,kind:'speaker',device:{...base,speaker:{...base.speaker,mode}},exit:null,state:'unknown',click:'select',double:null});
// Permission and setup hints use PermissionHint, covered in permissionHints.test.tsx.
for(const mode of ['receiver','muted','idle'] as const)cases.push({name:'microphone '+mode,kind:'microphone',device:{...base,microphone:{...source,mode}},exit:null,state:mode==='muted'?'micLocal':'receiving',click:mode==='muted'?'receiveOther':'stopReceive',double:mode==='muted'?'shareThis':'switchSend'});

beforeAll(()=>Object.defineProperty(window,'matchMedia',{value:()=>({matches:false,addEventListener(){},removeEventListener(){}})}));
afterEach(()=>{cleanup();vi.useRealTimers();setLanguage('en');});
it.each((['en','zh-Hans'] as const).flatMap((language,index)=>cases.map(c=>({...c,language,index}))))('$language $name shows only the state and its available gestures',async c=>{
  vi.useFakeTimers();setLanguage(c.language);
  const {container}=render(<OinkProvider><DeviceItem d={c.device} exitName={c.exit} now={0} selected={false} collapsed={false} onSelect={()=>{}} onToggle={()=>{}} onSpeaker={()=>{}} onMicrophone={()=>{}}/></OinkProvider>);
  fireEvent.pointerEnter(container.querySelectorAll('.dev-ico')[c.kind==='speaker'?2:3],{pointerType:'mouse'});
  await act(async()=>{await vi.advanceTimersByTimeAsync(1000);});
  const lines=Array.from(screen.getByRole('tooltip').querySelectorAll('.dev-ico__tip > span')).map(el=>el.textContent);
  const prefix=['Click: ','单击：'][c.index];
  const double=['Double-click: ','双击：'][c.index];
  expect(lines).toEqual([copy[c.state][c.index],prefix+copy[c.click][c.index],...(c.double?[double+copy[c.double][c.index]]:[])]);
});

it.each((['keyboard','mouse'] as const).flatMap(kind=>(['shared','local','disabled'] as const).flatMap(mode=>[false,true].map(canDisableMouse=>({kind,mode,canDisableMouse})))))('$kind $mode (mouse disable=$canDisableMouse) shows the available gestures',async({kind,mode,canDisableMouse})=>{
  vi.useFakeTimers();setLanguage('zh-Hans');
  const {container}=render(<OinkProvider><DeviceItem d={{...base,[kind]:mode,canDisableMouse}} now={0} selected={false} collapsed={false} onSelect={()=>{}} onToggle={()=>{}}/></OinkProvider>);
  fireEvent.pointerEnter(container.querySelectorAll('.dev-ico')[kind==='mouse'?0:1],{pointerType:'mouse'});
  await act(async()=>{await vi.advanceTimersByTimeAsync(1000);});
  const state={shared:'共享',local:'本地',disabled:'禁用'}[mode];
  const action=mode==='disabled'?'恢复共享':mode==='shared'?'停止共享':'切换为共享';
  expect([...screen.getByRole('tooltip').querySelectorAll('.dev-ico__tip > span')].map(line=>line.textContent)).toEqual([
    `${kind==='keyboard'?'键盘':'鼠标'}：${state}`,`单击：${action}`,
    ...(mode!=='disabled'&&(kind==='keyboard'||canDisableMouse)?['双击：禁用']:[]),
  ]);
});

it.each((['keyboard','mouse'] as const).flatMap(kind=>(['shared','local','disabled'] as const).map(mode=>({kind,mode}))))('en $kind $mode translates each tooltip line',async({kind,mode})=>{
  vi.useFakeTimers();setLanguage('en');
  const {container}=render(<OinkProvider><DeviceItem d={{...base,[kind]:mode,canDisableMouse:true}} now={0} selected={false} collapsed={false} onSelect={()=>{}} onToggle={()=>{}}/></OinkProvider>);
  fireEvent.pointerEnter(container.querySelector(`[data-glyph="${kind}"]`)!,{pointerType:'mouse'});
  await act(async()=>{await vi.advanceTimersByTimeAsync(1000);});
  const name=kind==='keyboard'?'Keyboard':'Mouse';
  const state={shared:'shared',local:'local',disabled:'disabled'}[mode];
  const single={shared:'Stop sharing',local:'Switch to Shared',disabled:'Resume sharing'}[mode];
  expect([...screen.getByRole('tooltip').querySelectorAll('.dev-ico__tip > span')].map(line=>line.textContent)).toEqual([
    name+': '+state,'Click: '+single,
    ...(mode==='disabled'?[]:['Double-click: Disable']),
  ]);
});
it.each((['keyboard','mouse'] as const).flatMap(kind=>[
  {kind,patch:{inputPermissionMissing:true}},
  {kind,patch:{actionability:{[kind]:'unavailable'}}},
  {kind,patch:{actionability:{[kind]:'open_permissions'}}},
  {kind,patch:{[kind]:'fault'}},
  {kind,patch:{[kind]:'unknown'}},
]))('$kind gates suppress double-click actions and hints: $patch',async({kind,patch})=>{
  vi.useFakeTimers();setLanguage('zh-Hans');
  const toggle=vi.fn(),grant=vi.fn();
  const {container}=render(<OinkProvider><DeviceItem d={{...base,group:'self',os:'mac',canDisableMouse:true,...patch} as Device} now={0} selected={false} collapsed={false} onSelect={()=>{}} onToggle={toggle} onGrantPermission={grant}/></OinkProvider>);
  const icon=container.querySelector(`[data-glyph="${kind}"]`)!;
  fireEvent.pointerEnter(icon,{pointerType:'mouse'});
  await act(async()=>{await vi.advanceTimersByTimeAsync(1000);});
  expect(screen.getByRole('tooltip').textContent).not.toContain('双击');
  fireEvent.click(icon,{detail:2});fireEvent.keyDown(icon,{key:'Enter',shiftKey:true});
  expect(toggle).not.toHaveBeenCalled();expect(grant).not.toHaveBeenCalled();
});

it.each(['en','zh-Hans'] as const)('shows the receive warning and explains an absent source in %s',async language=>{
  vi.useFakeTimers();setLanguage(language);
  const action=vi.fn();
  const {container}=render(<OinkProvider><DeviceItem d={{...base,microphone:{...source,mode:'idle',waitingForSource:true}}} now={0} selected={false} collapsed={false} onSelect={()=>{}} onMicrophone={action}/></OinkProvider>);
  const icon=container.querySelector('[data-glyph="microphone"]')!;
  expect(icon.querySelector('[data-badge="warning"]')).not.toBeNull();
  expect(icon.getAttribute('data-tone')).toBe('good');
  fireEvent.pointerEnter(icon,{pointerType:'mouse'});
  await act(async()=>{await vi.advanceTimersByTimeAsync(1000);});
  const copy={en:'No device is currently sharing a microphone','zh-Hans':'当前没有设备共享麦克风'};
  expect(screen.getByRole('tooltip').textContent).toContain(copy[language]);
  fireEvent.click(icon,{detail:1});expect(action).toHaveBeenCalledWith('local');
});

it('gives the reason when the speaker or microphone is unavailable',()=>{
  setLanguage('zh-Hans');
  expect(audioTooltip({...base,speaker:{...base.speaker,mode:'fault'},faults:{speaker:'清理未完成'}},'speaker',null)[0]).toBe('扬声器：不可用，清理未完成');
  expect(audioTooltip({...base,speaker:{...base.speaker,mode:'forwarding',selectedExitUnavailable:true}},'speaker',null)[0]).toBe('扬声器：不可用，所选音频出口不可用');
  expect(audioTooltip({...base,microphone:{...source,fault:{code:'device_unavailable'}}} as Device,'microphone',null)[0]).toBe('麦克风：不可用，设备不可用');
  expect(audioTooltip({...base,microphone:{...source,permissionGranted:false}},'microphone',null)[0]).toBe('麦克风：不可用，系统权限被拒绝');
});


it('explains a microphone forwarding loopback selection in every locale',()=>{
  const copy = {
    'zh-Hans':'麦克风：不可用，请在来源设备选择硬件麦克风，不能共享虚拟回环输入',
    en:'Microphone: Unavailable (Select a hardware microphone on the source device; a virtual loopback input cannot be shared)',
  };
  for (const locale of Object.keys(copy) as (keyof typeof copy)[]) {
    setLanguage(locale);
    expect(audioTooltip({...base,microphone:{...source,fault:{code:'microphone_loopback'}}} as Device,'microphone',null)[0]).toBe(copy[locale]);
  }
  setLanguage('zh-Hans');
});
