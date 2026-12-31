import { describe, it, expect } from 'vitest';
import type { Layout, Placement, Rect, Screen } from '../api/types';
import { layoutPlacements, presentScreens, renderLayout, visibleScreens } from './adapter';
import { cornerPoint, opposite, resizeFromCorner } from './geometry';
import { edgeProjections, sameProjections, tolerance } from './facing';
import { presentCards } from '../devices/project';
import type { DeviceCardsView } from '../api/cards';
import { displayMove, type DisplaySessions } from './extensions';

const screen = (display: string, bounds: Rect): Screen => ({
    key: { device: 'computer', display },
    device_name: 'Computer',
    os: 'macos',
    display: {
        key: display,
        name: display,
        bounds,
        pixel_width: 2000,
        pixel_height: 1200,
        reference_extent: null,
        rotation_deg: 0,
        is_primary: display === 'a',
        is_builtin: false,
        is_virtual: false,
    },
    origin: { x: 1 + bounds.x * .001, y: 2 + bounds.y * .001 },
    size: { w: bounds.w * .001, h: bounds.h * .001 },
    size_source: 'reported',
    gain: 1,
    hidden: false,
    device_disabled: false,
    online: true,
});
const layout = (screens: Screen[]): Layout => ({
    revision: 1,
    source: 'manual',
    geometry: { screens, bounds: { x: 0, y: 0, w: 4, h: 3 } },
});
const placement: Placement = { device: 'computer', origin: { x: 5, y: 6 }, scale: .002 };

describe('live extended desktops', () => {
    const source = { id: 'computer', group: 'self', name: 'Desk Mac' } as const;
    const viewer = { id: 'viewer', group: 'online', name: 'Studio' } as const;
    const second = { id: 'other', group: 'online', name: 'Laptop' } as const;
    const session = {
        id: '1234', display: true, direction: 'source', state: 'ready',
        peer: viewer.id, source_display_key: 'screen-2',
    } as const;
    const live: DisplaySessions = { localDeviceId: source.id, sessions: [session] };
    const tile = (owner: string, key: string, virtual: boolean, x = 0): Screen => {
        const value = screen(key, { x, y: 0, w: 1000, h: 600 });
        return {
            ...value,
            key: { device: owner, display: key },
            display: { ...value.display, name: 'Meldow Virtual Display', is_virtual: virtual },
        };
    };
    const physical = [tile(source.id, 'a', false), tile(viewer.id, 'screen-2', false), tile(second.id, 'c', false)];
    const extended = tile(source.id, 'screen-2', true, 1000);
    const generic = tile(source.id, 'other-virtual', true, 1000);
    const cards = [source, viewer, second];
    const renderTiles = (native: Screen[], context: DisplaySessions = live) =>
        presentScreens(renderLayout(layout(native), {}), cards, context);

    it('keeps physical display numbers stable when a session is inserted ahead of the viewer', () => {
        const before = renderTiles(physical);
        const current = renderTiles([physical[0], extended, ...physical.slice(1)]);
        expect(current.filter(s => !s.virtual).map(s => s.wallpaper)).toEqual(before.map(s => s.wallpaper));
        expect(current[1].wallpaper).toBe(3);
    });

    it('does not synthesize or replace tiles while the OS adds and removes one virtual display', () => {
        const before = renderTiles(physical);
        const current = renderTiles([...physical, extended]);
        const after = renderTiles(physical);
        expect([before.length, current.length, after.length]).toEqual([3, 4, 3]);
        expect(current.slice(0, 3).map(s => s.id)).toEqual(before.map(s => s.id));
        expect(after).toEqual(before);
        expect(before.some(s => s.extension)).toBe(false);
        expect(current.map(s => s.extension?.sessionId)).toEqual([undefined, undefined, undefined, '1234']);
        expect(current[3].extension).toMatchObject({
            sourceId: source.id, viewerId: viewer.id, sourceName: source.name, viewerName: viewer.name, state: 'ready',
        });
        expect(layoutPlacements(layout(physical), before)).toEqual(layoutPlacements(layout([...physical, extended]), current));
    });

    it('resolves the same source when the viewing device owns the local window', () => {
        const sessionFromViewer = { ...session, peer: source.id, direction: 'viewer' as const };
        const current = presentScreens(renderLayout(layout([...physical, extended]), {}), [
            { ...viewer, group: 'self' }, { ...source, group: 'online' }, second,
        ], { localDeviceId: viewer.id, sessions: [sessionFromViewer] });
        expect(current.find(s => s.extension)?.device).toBe(source.id);
        expect(current[3].extension).toEqual(renderTiles([extended])[0].extension);
    });

    it('labels the monitor that shows the picture while the source keeps its display off the canvas', () => {
        const place = { monitor: 'screen-2', covers: false };
        const context = (patch: object): DisplaySessions => ({ ...live, sessions: [{ ...session, place, ...patch }] });
        const current = renderTiles(physical, context({}));
        expect(current.map(s => s.shows?.sessionId)).toEqual([undefined, session.id, undefined]);
        expect(current[1].shows).toMatchObject({ sourceName: source.name, viewerName: viewer.name, state: 'ready' });
        expect(current.some(s => s.extension)).toBe(false);
        const onViewer = presentScreens(renderLayout(layout(physical), {}), [
            { ...viewer, group: 'self' }, { ...source, group: 'online' }, second,
        ], { localDeviceId: viewer.id, sessions: [{ ...session, place, peer: source.id, direction: 'viewer' }] });
        expect(onViewer.map(s => s.shows)).toEqual(current.map(s => s.shows));
        // The display of an earlier version has a tile of its own, and only that one is labelled.
        const earlier = renderTiles([...physical, extended], context({}));
        expect(earlier.filter(s => s.extension || s.shows).map(s => s.id)).toEqual(['computer:screen-2']);
        for (const patch of [{ place: null }, { place: { ...place, monitor: 'unknown' } }, { state: 'closed' }, { display: false }]) {
            expect(renderTiles(physical, context(patch)).some(s => s.shows)).toBe(false);
        }
        expect(presentScreens(current, cards).some(s => s.shows)).toBe(false);
    });

    it('offers the other monitors of the computer that shows the picture, on both computers', () => {
        const own = [tile(source.id, 'a', false), tile(source.id, 'b', false, 1000)];
        const shown = [tile(viewer.id, 'screen-2', false), tile(viewer.id, 'screen-3', false, 1000)];
        const running = { ...session, place: { monitor: 'screen-2', covers: true } };
        const offered = (tiles: Screen[], context: DisplaySessions) => presentScreens(renderLayout(layout(tiles), {}), cards, context)
            .flatMap(s => { const move = displayMove(s, context); return move ? [{ at: s.id, ...move }] : []; });
        const onSource = (patch: object = {}): DisplaySessions => ({ ...live, sessions: [{ ...running, ...patch }] });
        const other = { at: 'viewer:screen-3', sessionId: session.id, monitor: 'screen-3' };
        expect(offered([...own, ...shown, physical[2]], onSource())).toEqual([other]);
        expect(offered([...own, ...shown, physical[2]], { localDeviceId: viewer.id,
            sessions: [{ ...running, peer: source.id, direction: 'viewer' }] })).toEqual([other]);
        // A viewer of an earlier version does not tell where the picture is.
        expect(offered([...own, ...shown], onSource({ place: null })).map(move => move.monitor)).toEqual(['screen-2', 'screen-3']);
        expect(offered([...own, shown[0]], onSource({ place: null }))).toEqual([]);
        for (const patch of [{ state: 'connecting' }, { state: 'closed' }, { display: false }]) {
            expect(offered([...own, ...shown], onSource(patch))).toEqual([]);
        }
    });

    it('ignores identical product names, coordinates and keys belonging to another device', () => {
        const impostor = tile(second.id, 'screen-2', true, 1000);
        expect(renderTiles([...physical, generic, impostor]).every(s => !s.extension)).toBe(true);
        const current = renderTiles([...physical, generic, impostor, extended]);
        expect(current.filter(s => s.extension).map(s => s.id)).toEqual(['computer:screen-2']);
        expect(current.filter(s => s.virtual)).toHaveLength(3);
        const wrongKey = { ...extended, display: { ...extended.display, key: 'not-the-layout-key' } };
        expect(renderTiles([wrongKey])[0].extension).toBeUndefined();
        const sameKeyPhysical = tile(source.id, 'screen-2', false, 1000);
        expect(renderTiles([sameKeyPhysical])[0].extension).toBeUndefined();
        expect(renderTiles([extended, sameKeyPhysical]).every(s => !s.extension)).toBe(true);
    });

    it('associates different sessions independently and rejects ambiguous sessions in any order', () => {
        const other = { ...session, id: '4321', peer: second.id, source_display_key: generic.key.display };
        const both = renderTiles([extended, generic], { ...live, sessions: [other, session] });
        expect(both.map(s => s.extension?.viewerName)).toEqual([viewer.name, second.name]);
        const collision = { ...other, source_display_key: extended.key.display };
        for (const sessions of [[session, collision], [collision, session], [session, { ...other, id: session.id }]]) {
            expect(renderTiles([extended, generic], { ...live, sessions }).every(s => !s.extension)).toBe(true);
        }
    });

    it('always recomputes session status and names, including when reusing a screen from history', () => {
        const prior = renderTiles([extended], { ...live, sessions: [{ ...session, state: 'connecting' }] });
        expect(prior[0].extension?.state).toBe('connecting');
        const latest = presentScreens(prior, [source, { ...viewer, name: 'Renamed' }], live);
        expect(latest[0].extension).toMatchObject({ state: 'ready', viewerName: 'Renamed' });
        expect(presentScreens(latest, cards)[0].extension).toBeUndefined();
        expect(presentScreens(latest, [source], live)[0].extension).toBeUndefined();
        expect(presentScreens(latest, [source, { ...viewer, group: 'offline' }], live)[0].extension).toBeUndefined();
        expect(presentScreens(latest, cards, { ...live, localDeviceId: viewer.id })[0].extension).toBeUndefined();
        for (const patch of [
            { state: 'closed' as const }, { state: 'failed' as const }, { display: false }, { peer: source.id },
            { source_display_key: null }, { source_display_key: undefined }, { source_display_key: '' },
            { source_display_key: 'unknown' }, { direction: 'viewer' as const },
        ]) {
            expect(presentScreens(latest, cards, { ...live, sessions: [{ ...session, ...patch }] })[0].extension).toBeUndefined();
        }
        expect(latest[0].extension?.viewerName).toBe('Renamed');
    });
});

it.each(['disconnected','connecting','address_stale'] as const)('uses the device-list offline group for %s and follows reconnect across history',reason=>{
    const value=layout([screen('a',{x:0,y:0,w:1000,h:600}),screen('b',{x:1000,y:0,w:800,h:600})]);
    const history=renderLayout(value,{'computer:a':'wallpaper.png'},[placement]);
    const cards:DeviceCardsView={schema:1,stream:'canvas',revision:'1',group:null,generatedAtMs:0,exitVolume:null,emergencyDelivery:null,cards:[{
        device:'computer',name:'Computer',isSelf:false,os:'windows',logo:'windows10',section:'offline',
        connection:{kind:'offline',reason,signal:{kind:'offline',rttMs:null,bars:0,colour:'grey'}},
        lastSeenMs:null,status:null,pause:null,
    }]};
    const offline=presentScreens(history,presentCards(cards,[]));
    expect(offline.map(s=>s.offline)).toEqual([true,true]);
    expect(offline[0].image).toBe('wallpaper.png');
    cards.cards[0]={...cards.cards[0],section:'online',connection:{kind:'online',signal:{kind:'unknown',rttMs:null,bars:0,colour:'grey'}}};
    const online=presentScreens(offline,presentCards(cards,[]));
    expect(online.map(s=>s.offline)).toEqual([false,false]);
    expect(online[0].image).toBe('wallpaper.png');
    expect(online.map(s=>[s.x,s.y,s.w,s.h])).toEqual(history.map(s=>[s.x,s.y,s.w,s.h]));
    expect(history.every(s=>!s.offline)).toBe(true);
});

describe('group placement adapter and history projection', () => {
    it('renders one saved device transform over current native geometry', () => {
        const value = layout([
            screen('a', { x: 0, y: 0, w: 1000, h: 600 }),
            screen('b', { x: 1000, y: -200, w: 800, h: 500 }),
        ]);
        const rendered = renderLayout(value, {}, [placement]);
        expect(rendered[0]).toMatchObject({ x: 5 * 4096, y: 6 * 4096, w: 2 * 4096, h: 1.2 * 4096 });
        expect(rendered[1]).toMatchObject({ x: 7 * 4096, y: 5.6 * 4096, w: 1.6 * 4096, h: 1 * 4096 });
        expect(layoutPlacements(value, rendered)).toEqual([placement]);
    });

    it('undoing a device transform never restores an obsolete OS arrangement', () => {
        const changed = layout([
            screen('a', { x: 0, y: 0, w: 1000, h: 600 }),
            screen('b', { x: -800, y: -500, w: 800, h: 500 }),
            screen('c', { x: 1000, y: 0, w: 500, h: 500 }),
        ]);
        const rendered = renderLayout(changed, {}, [placement]);
        expect(rendered[1]).toMatchObject({ x: 3.4 * 4096, y: 5 * 4096, w: 1.6 * 4096, h: 1 * 4096 });
        expect(rendered[2]).toMatchObject({ x: 7 * 4096, y: 6 * 4096, w: 1 * 4096, h: 1 * 4096 });
        expect(rendered.every(s => s.groupSize === 3)).toBe(true);
    });
});

it('keeps resized native geometry and facing intervals through the frozen placement adapter', () => {
    const native = [{ w: 3840, h: 2160 }, { w: 1728, h: 1117 }, { w: 1728, h: 1117 }];
    const starts = [{ x: 493, y: 0, w: 741 }, { x: 0, y: 416.8125, w: 604 }, { x: 604, y: 472.8125, w: 604 }];
    const value = layout(native.map((r, i) => ({ ...screen(String(i), { x: 0, y: 0, ...r }), key: { device: String(i), display: String(i) } })));
    const shown = renderLayout(value, {}, starts.map((r, i) => ({ device: String(i), origin: { x: r.x / 4096, y: r.y / 4096 }, scale: r.w / native[i].w / 4096 })));
    for (const corner of ['nw', 'ne', 'sw', 'se'] as const) {
        const point = cornerPoint(shown[1], corner);
        const edited = shown.map((r, i) => i === 1 ? { ...r, ...resizeFromCorner(r, corner, { x: point.x + 73.3, y: point.y + 49.1 }, 1) } : r);
        const expanded = renderLayout(value, {}, layoutPlacements(value, edited));
        const eps = tolerance(edited);
        expect(sameProjections(edgeProjections(edited), edgeProjections(expanded), eps)).toBe(true);
        for (const key of ['x', 'y', 'w', 'h'] as const)
            expect(expanded[1][key]).toBeCloseTo(edited[1][key], 10);
        const expected = cornerPoint(shown[1], opposite[corner]);
        const actual = cornerPoint(expanded[1], opposite[corner]);
        expect(actual.x).toBeCloseTo(expected.x, 10);
        expect(actual.y).toBeCloseTo(expected.y, 10);
    }
});

it.each(['disconnected', 'connecting', 'address_stale'] as const)(
    'keeps hidden screens and disabled devices out of the %s canvas through history and reconnect', reason => {
        const value = layout([
            screen('a', {x:0,y:0,w:1000,h:600}),
            {...screen('b', {x:1000,y:0,w:800,h:600}), hidden:true, online:false},
            {...screen('c', {x:1800,y:0,w:800,h:600}), key:{device:'disabled',display:'c'}, device_disabled:true, online:false},
        ]);
        const cards:DeviceCardsView={schema:1,stream:'visibility',revision:'1',group:null,generatedAtMs:0,
            exitVolume:null,emergencyDelivery:null,cards:[{
                device:'computer',name:'Computer',isSelf:false,os:'windows',logo:'windows10',section:'offline',
                connection:{kind:'offline',reason,signal:{kind:'offline',rttMs:null,bars:0,colour:'grey'}},
                lastSeenMs:100,status:null,pause:null,
            }]};
        const devices=presentCards(cards,[]);
        const history=presentScreens(renderLayout(value,{},[placement]),devices);
        expect(visibleScreens(history,value,devices).map(s=>s.id)).toEqual(['computer:a']);
        expect(history).toHaveLength(3); // Hidden geometry remains available to placement history.
        cards.cards[0]={...cards.cards[0],section:'online',connection:{kind:'online',signal:{kind:'unknown',rttMs:null,bars:0,colour:'grey'}}};
        const reconnected=presentCards(cards,[]);
        expect(visibleScreens(presentScreens(history,reconnected),value,reconnected).map(s=>s.id)).toEqual(['computer:a']);
    },
);

it('hides every paused computer screen and restores exact stored geometry after resume', () => {
    const value = layout([
        screen('a', {x:0,y:0,w:1000,h:600}),
        screen('b', {x:1000,y:-200,w:800,h:500}),
    ]);
    const shown = renderLayout(value, {}, [placement]);
    const devices = [{id:'computer',screenSharing:true,screen:'shared' as const,paused:true}];
    expect(visibleScreens(shown,value,devices)).toEqual([]);
    expect(value.geometry.screens.every(s=>!s.hidden && !s.device_disabled)).toBe(true);
    const resumed = visibleScreens(shown,value,[{...devices[0],paused:false}]);
    expect(resumed).toEqual(shown);
    expect(layoutPlacements(value,resumed)).toEqual([placement]);
});


it('excludes missing AX at view time and restores all geometry without changing hidden flags', () => {
    const value = layout([
        screen('a', {x:0,y:0,w:1000,h:600}),
        {...screen('b', {x:1000,y:-200,w:800,h:500}),hidden:true},
        {...screen('c', {x:1800,y:0,w:800,h:600}),key:{device:'peer',display:'c'}},
    ]);
    const before = structuredClone(value);
    const shown = renderLayout(value, {}, [placement]);
    const owner = {id:'computer',screenSharing:true,screen:'shared' as const,accessibilityMissing:true};
    expect(visibleScreens(shown,value,[owner]).map(s=>s.id)).toEqual(['peer:c']);
    expect(shown).toHaveLength(3);
    const restored = visibleScreens(shown,value,[{...owner,accessibilityMissing:false}]);
    expect(restored.map(s=>s.id)).toEqual(['computer:a','peer:c']);
    expect(restored[0]).toEqual(shown[0]);
    expect(value).toEqual(before);
});

it('keeps a joining display out of the live canvas until its owner publishes visibility', () => {
    const peer = { id: 'computer', group: 'online' as const, screen: 'shared' as const };
    const pending = layout([{ ...screen('b', { x: 1000, y: -200, w: 800, h: 500 }), online: false, visibility_pending: true }]);
    const geometry = renderLayout(pending, {}, [placement]);
    expect(visibleScreens(geometry, pending, [peer])).toEqual([]);
    expect(visibleScreens(geometry, pending, [{ ...peer, group: 'offline' }])).toEqual(geometry);
    expect(pending.geometry.screens[0].hidden).toBe(false);
    const received = { ...pending.geometry.screens[0], online: true, visibility_pending: false };
    expect(visibleScreens(geometry, layout([{ ...received, hidden: true }]), [peer])).toEqual([]);
    expect(visibleScreens(geometry, layout([received]), [peer])).toEqual(geometry);
});
