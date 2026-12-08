import type { TrailArt } from '../art/trail.ts';
import { clamp, poseAt, rampAt, smoothstep } from './cues.ts';
import {
    approach,
    type Box,
    leanOf,
    planTrail,
    sampleTrail,
    spring,
    type TrailLayout,
    type TrailMetrics,
    type TrailPlan,
    type TrailSample,
} from './path.ts';
import { build, frameSelector, place, type Scene } from './scene.ts';
import { apply, drive, stateAt, type Track, tracksOf } from './tracks.ts';

/*
 * 首页小幽灵的页面脚本：取来 `trail.json`，在容器里搭好画面，量出页面布局排好路线，再跟着滚动摆放。
 *
 * 位置、姿势、眼神、小手与灯光都只由滚动的距离决定，交给滚动时间线：浏览器按滚动的距离直接算出来，
 * 与页面的滚动在同一帧里，不落后、不抖；不支持滚动时间线的浏览器由每帧的回调按滚动的距离写上同样的样式。
 * 只有顺着方向的倾斜、停着时的上下飘动、演示窗口里做完一步时的反应随时间变化，由每帧的回调摆在里面一层。
 * 滚动的回调里不读布局；标签页藏起来时停下。访客要求减少动态效果时整个拆掉，页面回到静止的样子。
 *
 * 路线经过两种 Diff 视图的画框时，掰开画框的一段里页面定格：整页内容粘在视口上，滚动只推进这场戏，见 `pin`。
 */

/** 停稳之后上下飘动一个来回的秒数。 */
const bobPeriod = 3.4;

/** 宽屏上飘动的幅度，CSS 像素；幽灵小时按比例减小。 */
const bobHeight = 5;

/** 飘着时轻轻点头：一个来回的秒数，以及往两边各歪多少度。 */
const nod = { period: 3.9, degrees: 1.1 };

/** 贴纸投影在图标网格里挪开的量：身体转过一个角度时，投影仍落在原来的方向上。 */
const castOffset = [6, 14] as const;

/** 演示窗口里做完一步时，幽灵眼睛亮起的毫秒数。 */
const flashTime = 1200;

/** 演示窗口里做完一步、幽灵不在窗口边时轻轻一跳的毫秒数。 */
const hopTime = 420;

/** 轻轻一跳的高度，CSS 像素；幽灵小时按比例减小。 */
const hopHeight = 10;

/** 身体顺着横向速度倾斜：弹簧的固有角频率与阻尼比。停下时身子晃一下再摆正。 */
const leanSpring = { omega: 7, zeta: 0.55 };

/** 横向速度先平滑一下再定倾角：差距在这么多秒后剩下约三分之一。 */
const velocityLag = 0.06;

/** 演示窗口右边一行右端空着的地方：差异区里文件名下面那一行概要，文字靠左。 */
const gripSelector = '.sd-diff-summary';

/** 演示窗口里做完一步时发出的事件。 */
const demoEvents = ['spooky-demo:staged', 'spooky-demo:committed', 'spooky-demo:pushed'] as const;

/** 访客在图例里选了一项时，画框演到那种视图用的毫秒数：与画框自己演一遍的时长相同，见 `DiffViews.astro`。 */
const glideTime = 900;

/** 整页内容的容器：小幽灵的容器在它里面，页面定格时由它粘在视口上，见 `Trail.astro`。 */
const contentSelector = '.main-frame';

/** 访客自己滚动页面的几种动作：滚轮、触摸与按键。 */
const scrollInputs = ['wheel', 'touchstart', 'keydown'] as const;

/** 跟着滚动距离切换、写在 `<html>` 上的开关。 */
const flags = ['trail', 'trailRest', 'trailHome', 'trailLinked'] as const;

/** 页面上各块内容：幽灵横穿页面时从它们之间的空当过。 */
const blockSelector = [
    '.hero .app-icon',
    '.hero .name',
    '.hero h1',
    '.hero .tagline',
    '.hero-demo .actions',
    '.hero-demo .note',
    '.sd-window',
    '.section-header',
    '.diagram',
    '.more',
    '.feature .text',
    '.feature .media',
    '[data-art="reveal"]',
    '.point',
    '.closing [data-art]',
    '.closing h2',
    '.closing .actions',
    '.closing .summary',
    '.site-footer',
].join(', ');

/** 取来的画；拆掉再开启时不再取第二次。 */
let artRequest: Promise<TrailArt> | undefined;

/**
 * 浏览器恢复的滚动距离是不是还原样留着：页面由重新加载或前进、后退打开，小幽灵又跟着页面一起启动时是，
 * 换过一次定格之后不再是，见 `pin`。
 */
let restored = false;

/** 在首页启动小幽灵；访客切换 “减少动态效果” 时跟着拆掉或重新开始。 */
export function startTrail(): void {
    const root = document.querySelector<HTMLElement>('.trail[data-trail-source]');
    const reduce = matchMedia('(prefers-reduced-motion: reduce)');
    const [navigation] = performance.getEntriesByType('navigation');
    let stop: (() => void) | undefined;

    if (!root) {
        return;
    }

    // 访客要求减少动态效果时小幽灵不跟着页面启动：之后再开启，页面上已经是访客自己滚到的位置
    restored =
        !reduce.matches &&
        navigation instanceof PerformanceNavigationTiming &&
        (navigation.type === 'reload' || navigation.type === 'back_forward');

    const update = (): void => {
        if (reduce.matches) {
            stop?.();
            stop = undefined;

            return;
        }

        stop ??= run(root);
    };

    reduce.addEventListener('change', update);
    update();
}

/** 搭好画面、开始跟着滚动；返回拆掉一切的函数。 */
function run(root: HTMLElement): () => void {
    let teardown: (() => void) | undefined;
    let cancelled = false;

    artRequest ??= fetch(root.dataset.trailSource ?? '').then(async (response) => {
        if (!response.ok) {
            throw new Error(`trail.json ${response.status}`);
        }

        return (await response.json()) as TrailArt;
    });

    artRequest
        .then((art) => {
            if (!cancelled) {
                teardown = animate(root, art);
            }
        })
        .catch(() => {
            // 取不到画时页面保持静止的样子
            artRequest = undefined;
        });

    return () => {
        cancelled = true;
        teardown?.();
    };
}

/** 由弹簧带着的一个量：当前的值与速度。 */
interface Channel {
    /** 当前的值 */
    value: number;

    /** 每秒变化多少 */
    speed: number;
}

/** 逐帧摆放里面一层的状态。 */
interface Motion {
    /** 上一帧的时间，毫秒 */
    time: number;

    /** 上一帧的滚动距离 */
    s: number;

    /** 上一帧幽灵在屏幕上的 x，用来算横向速度 */
    x: number;

    /** 平滑过的横向速度，px / s */
    velocity: number;

    /** 身体顺着横向速度的倾角，度 */
    lean: Channel;

    /** 飘动的相位，秒 */
    phase: number;

    /** 演示窗口里做完一步的反应到这个时间为止，毫秒 */
    flash: number;
}

/** 排好的路线连同它的布局与轨道；`driven` 为真时轨道已交给滚动时间线。 */
interface Course {
    /** 页面布局 */
    layout: TrailLayout;

    /** 路线 */
    plan: TrailPlan;

    /** 各条轨道 */
    tracks: readonly Track[];

    /** 轨道是否已交给滚动时间线 */
    driven: boolean;
}

/** 量布局、排路线并跟着滚动摆放；返回拆掉一切的函数。 */
function animate(root: HTMLElement, art: TrailArt): () => void {
    const scene = build(root, art);
    const metrics = metricsOf(art, scene.paw?.paint);
    const timeline =
        'ScrollTimeline' in window
            ? new ScrollTimeline({ source: document.documentElement })
            : undefined;
    const animations = new Map<Element, Animation>();
    const motion: Motion = {
        time: 0,
        s: scrollY,
        x: 0,
        velocity: 0,
        lean: { value: 0, speed: 0 },
        phase: 0,
        flash: 0,
    };
    let course: Course | undefined;
    let frame = 0;

    // 停下正滚向图例选中项的那一趟；还没有滚过时是空
    let halt: (() => void) | undefined;

    // 量出布局、排好路线，换上滚动时间线的关键帧
    const relayout = (): void => {
        const layout = measure(root);
        const plan = layout ? planTrail(layout, metrics) : undefined;

        cancelAnimationFrame(frame);
        frame = 0;

        // 路线不经过画框时不接管它
        if (scene.frame && !plan?.frame) {
            animations.get(scene.frame)?.cancel();
            animations.delete(scene.frame);
            handBack(scene.frame);
        }

        // 能滚动的整段距离含定格的一段，换上之后再取
        pin(root, plan?.frame?.pin);

        // 首页缺了哪一块时退回静止的样子
        if (!layout || !plan) {
            course = undefined;
            root.style.height = '0';
            delete document.documentElement.dataset.trail;

            return;
        }

        const range = document.documentElement.scrollHeight - document.documentElement.clientHeight;
        const tracks = tracksOf(scene, art, plan, layout);
        const driven = timeline !== undefined && range > 0;

        root.style.height = `${layout.end + layout.height}px`;
        place(scene, art, layout);

        if (driven) {
            drive(tracks, art, plan, range, timeline, animations);
        } else {
            animations.forEach((animation) => animation.cancel());
            animations.clear();
        }

        course = { layout, plan, tracks, driven };

        // 先摆好这一帧，再让页面上的画让出幽灵：两者在同一帧里交接，看不出换过
        motion.time = 0;
        tick(performance.now());
        document.documentElement.dataset.trail = '';
    };

    const tick = (now: number): void => {
        frame = 0;

        if (!course) {
            return;
        }

        const seconds = motion.time ? Math.min((now - motion.time) / 1000, 0.05) : 0;
        const moving = step(root, scene, art, course, motion, now, seconds);

        motion.time = now;

        if (moving) {
            frame = requestAnimationFrame(tick);
        }
    };

    // 滚动的回调只负责叫醒下一帧
    const wake = (): void => {
        if (frame || document.hidden) {
            return;
        }

        motion.time = 0;
        frame = requestAnimationFrame(tick);
    };

    const pause = (): void => {
        if (!document.hidden) {
            wake();

            return;
        }

        cancelAnimationFrame(frame);
        frame = 0;
    };

    // 演示窗口里做完一步时，停在窗口边的幽灵眼睛亮一下，别处的轻轻一跳
    const flash = (): void => {
        motion.flash = performance.now() + flashTime;
        wake();
    };

    // 访客在图例里选了一项：滚到定格的一段里画框合拢着停在那种视图的一头，这场戏跟着滚动正着或倒着演过去。
    // `change` 只在访客操作时触发，跟着换面同步选中项时不会
    const choose = (event: Event): void => {
        const span = course?.plan.frame?.pin;

        if (!span) {
            return;
        }

        const { value } = event.target as HTMLInputElement;

        // 上一趟还没滚完时先停下，改滚向新选的一项
        halt?.();
        halt = glideTo(value === 'unified' ? span[0] : span[1], span);
    };

    // 访客自己滚动时，立刻停下正滚向图例选中项的那一趟
    const interrupt = (): void => halt?.();

    // 按下 Tab 键那一刻滚动的距离，换焦点的那一次用掉；别的时候是空
    let tabbed: number | undefined;

    // 按下的是 Tab 键时记下滚动的距离
    const press = ({ key }: KeyboardEvent): void => {
        tabbed = key === 'Tab' ? scrollY : undefined;
    };

    // 键松开、窗口失去焦点时，没有用掉的那一次作废
    const release = (): void => {
        tabbed = undefined;
    };

    // Tab 键把焦点移到视口外的元素上时，浏览器按那一刻的布局滚过去；滚过了定格的一段，粘住的位移一变就差出这么多，
    // 元素仍在视口外：下一帧补到它本来要露出的位置。
    // 只认 Tab 键换的焦点：点击或脚本换焦点时浏览器不一定滚动，访客自己滚过的距离会被当成它滚的
    const follow = ({ target }: FocusEvent): void => {
        const span = course?.plan.frame?.pin;
        const header = course?.layout.header ?? 0;
        const from = tabbed;

        tabbed = undefined;

        if (from === undefined || !span || !(target instanceof Element)) {
            return;
        }

        // 滚动的距离为 s 时，整页内容粘住的位移
        const held = (s: number): number => clamp(s - span[0], 0, span[1] - span[0]);

        requestAnimationFrame(() => {
            // 元素已经露出来，或者粘住的位移没有变：浏览器滚到的位置不用补
            const { top, bottom } = target.getBoundingClientRect();
            const shown = top >= header && bottom <= document.documentElement.clientHeight;

            if (shown || held(scrollY) === held(from)) {
                return;
            }

            // 浏览器要让视口顶边落在这个 y 上
            const aim = scrollY - held(from);

            scrollTo({
                top: aim > span[0] ? aim + span[1] - span[0] : aim,
                behavior: 'instant',
            });
        });
    };

    // 只改了视口的高度时页面本身的尺寸不变，ResizeObserver 不会报告，能滚动的距离却变了
    const resize = (): void => {
        if (document.documentElement.clientHeight !== course?.layout.height) {
            relayout();
        }
    };

    const observer = new ResizeObserver(relayout);
    const content = root.closest(contentSelector);

    // 只看整页内容的尺寸：定格时垫在它下面的空白不算，换上定格不会再触发一次
    if (content) {
        observer.observe(content);
    }

    addEventListener('resize', resize);
    addEventListener('scroll', wake, { passive: true });

    document.addEventListener('visibilitychange', pause);
    document.addEventListener('focusin', follow);
    addEventListener('keydown', press);
    addEventListener('keyup', release);
    addEventListener('blur', release);
    demoEvents.forEach((name) => document.addEventListener(name, flash));
    scene.frame?.parentElement?.addEventListener('change', choose);

    // 这几个监听装一次、留到拆掉，不跟着每一趟滚动装上再摘掉：
    // WebKit 里窗口上的滚轮监听从无到有、从有到无时，页面都要停住约 0.3 秒不出帧
    if (scene.frame) {
        scrollInputs.forEach((name) => addEventListener(name, interrupt, { passive: true }));
    }

    void document.fonts.ready.then(relayout);

    return () => {
        observer.disconnect();
        cancelAnimationFrame(frame);
        halt?.();
        animations.forEach((animation) => animation.cancel());
        removeEventListener('resize', resize);
        removeEventListener('scroll', wake);
        scrollInputs.forEach((name) => removeEventListener(name, interrupt));
        document.removeEventListener('visibilitychange', pause);
        document.removeEventListener('focusin', follow);
        removeEventListener('keydown', press);
        removeEventListener('keyup', release);
        removeEventListener('blur', release);
        demoEvents.forEach((name) => document.removeEventListener(name, flash));
        scene.frame?.parentElement?.removeEventListener('change', choose);
        scene.lamps?.remove();
        scene.beams.forEach((beam) => beam.style.removeProperty('opacity'));

        if (scene.frame) {
            handBack(scene.frame);
        }

        pin(root, undefined);
        root.replaceChildren();
        root.style.removeProperty('height');
        root.removeAttribute('data-still');

        for (const name of flags) {
            delete document.documentElement.dataset[name];
        }
    };
}

/**
 * 摆好一帧：里面一层加上倾斜、飘动与做完一步时的反应，切换跟着滚动距离的几个开关；
 * 轨道没有交给滚动时间线时，另按这一刻的滚动距离写上各个元素的样式。
 *
 * 返回是否还要下一帧：滚动停下、身子停稳、也不飘动时不再请求。
 */
function step(
    root: HTMLElement,
    scene: Scene,
    art: TrailArt,
    course: Course,
    motion: Motion,
    now: number,
    seconds: number,
): boolean {
    const { plan, tracks, driven } = course;
    const s = scrollY;
    const sample = sampleTrail(plan, s);

    if (!driven) {
        apply(tracks, stateAt(art, plan, s));
    }

    // 横向速度只算幽灵自己在屏幕上的移动，平滑之后定倾角
    const velocity = seconds > 0 ? (sample.x - motion.x) / seconds : 0;

    motion.velocity = approach(motion.velocity, velocity, seconds, velocityLag);
    motion.x = sample.x;
    motion.phase += seconds;

    // 停在窗口边时做完一步，眼睛亮一下；在别处时轻轻一跳，跳起的高度从做完那一刻起先升后落
    const flashing = now < motion.flash;
    const atWindow = plan.hide.mode === 'side' && s >= plan.hide.from && s <= plan.hide.to;
    const hop = flashing && !atWindow
        ? Math.sin(Math.PI * Math.min((now - motion.flash + flashTime) / hopTime, 1))
        : 0;

    scene.eyeLayer.classList.toggle('flash', flashing && atWindow);
    toggles(root, plan, s);

    if (scene.frame && plan.frame) {
        syncLegend(scene.frame, plan.frame.swap, s);
    }

    // 投影的偏移按正显示得多的那个姿势的画面比例算
    const blend = poseAt(plan.poses, s);
    const frameWidth = art.poses[blend.t < 0.5 ? blend.from : blend.to].viewBox[2];

    const swaying = sway(scene, art, motion, sample, frameWidth, hop, seconds);
    const scrolled = s !== motion.s;

    motion.s = s;

    return scrolled || swaying || sample.bob > 0 || flashing;
}

/**
 * 里层的倾斜、飘动与轻轻一跳：身体顺着横向速度倾斜，由弹簧带着，停下时晃一下再摆正；飘着时上下浮动、轻轻点头。
 *
 * 投影另补上转动带来的偏移，`frameWidth` 是正显示的姿势画面在图标网格里的宽度。返回身子是否还在晃。
 */
function sway(
    scene: Scene,
    art: TrailArt,
    motion: Motion,
    sample: TrailSample,
    frameWidth: number,
    hop: number,
    seconds: number,
): boolean {
    const [width] = art.size;
    const scale = sample.u / art.unit;
    const leaning = pull(motion.lean, leanOf(motion.velocity), seconds) || Math.abs(motion.velocity) > 0.5;
    const nodding = sample.bob * nod.degrees * Math.sin(2 * Math.PI * (motion.phase / nod.period + 0.3));
    const angle = motion.lean.value + nodding;

    // 上下浮动与跳起都是屏幕上竖直方向的位移，宽屏上按原幅度，幽灵小时按比例减小
    const fit = Math.min(scale / 0.79, 1);
    const bob = sample.bob * Math.sin((motion.phase * 2 * Math.PI) / bobPeriod) * bobHeight;
    const lift = (bob - hop * hopHeight) * fit;
    const [liftX, liftY] = local(0, lift, sample.roll, scale);
    const body = `translate(${liftX.toFixed(2)}px, ${liftY.toFixed(2)}px) rotate(${angle.toFixed(2)}deg)`;

    scene.ghosts.edge.inner.style.transform = body;
    scene.ghosts.paint.inner.style.transform = body;
    scene.ghosts.paw.inner.style.transform = body;

    // 投影画在身体右下方：身体一共转过翻转加倾斜的角度，把投影挪回原来的方向
    const grid = (width / frameWidth) * scale;
    const radians = ((sample.roll + angle) * Math.PI) / 180;
    const [dx, dy] = [castOffset[0] * grid, castOffset[1] * grid];
    const shiftX = dx - (dx * Math.cos(radians) - dy * Math.sin(radians));
    const shiftY = dy - (dx * Math.sin(radians) + dy * Math.cos(radians));
    const [castX, castY] = local(shiftX, shiftY + lift, sample.roll, scale);

    scene.ghosts.shadow.inner.style.transform =
        `translate(${castX.toFixed(2)}px, ${castY.toFixed(2)}px) rotate(${angle.toFixed(2)}deg)`;

    return leaning;
}

/**
 * 跟着滚动距离切换的几个开关：图标与满怀自己显示幽灵的时候，以及示意图里的 SSH 连接开始传输之后。
 */
function toggles(root: HTMLElement, plan: TrailPlan, s: number): void {
    const page = document.documentElement;
    const rest = s < plan.rest;
    const home = s >= plan.home;

    flag(page, 'trailRest', rest);
    flag(page, 'trailHome', home);

    // 示意图里机架的灯亮着时，SSH 连接才在传输
    flag(page, 'trailLinked', rampAt(plan.lamps, s) > 0);

    if (root.hasAttribute('data-still') !== (rest || home)) {
        root.toggleAttribute('data-still', rest || home);
    }
}

/**
 * 接管画框时让图例跟着换面的进度走：翻过一半之前选中单栏，之后选中两栏。
 *
 * `data-driven` 记着上次同步到的一项，只在变了时写：访客自己点选的一项留到下次翻过一半。
 */
function syncLegend(frame: HTMLElement, swap: readonly [number, number], s: number): void {
    const view = s < (swap[0] + swap[1]) / 2 ? 'unified' : 'side-by-side';

    if (frame.dataset.driven === view) {
        return;
    }

    const input = frame.parentElement?.querySelector<HTMLInputElement>(`input[value="${view}"]`);

    frame.dataset.driven = view;

    if (input) {
        input.checked = true;
    }
}

/**
 * 把页面滚到定格的一段 `span` 里的 `top`，缓起缓停：在这一段里滚用固定的时长，页面不动，画框演到那种视图；
 * 页面还在这一段之外时，先按同样的速度滚到它近的一头，最多也用这么长。返回停下这一趟的函数。
 *
 * 浏览器自带的平滑滚动时长不由页面定，Chrome 里只有约 0.3 秒，跟着滚动演的戏一闪而过。
 */
function glideTo(top: number, span: readonly [number, number]): () => void {
    const start = scrollY;

    // 定格的一段里离页面此刻最近的位置，以及先滚到那里用的时长
    const entry = clamp(start, span[0], span[1]);
    const lead = Math.min(Math.abs(entry - start) / (span[1] - span[0]), 1) * glideTime;
    const began = performance.now();
    let frame = 0;

    // 每帧按已过的时间算出该滚到哪里：前一段滚到定格的位置，后一段演到选中的视图
    const advance = (now: number): void => {
        // 这一帧的时间可能比开始的时刻还早：帧已经排好，点击在它的回调之前才处理
        const elapsed = Math.max(now - began, 0);
        const [from, to, t] = elapsed < lead
            ? [start, entry, elapsed / lead]
            : [entry, top, clamp((elapsed - lead) / glideTime, 0, 1)];

        scrollTo({ top: from + (to - from) * smoothstep(t), behavior: 'instant' });

        // 还没滚到定格的位置，或者这场戏还没演完
        if (elapsed < lead || (t < 1 && to !== from)) {
            frame = requestAnimationFrame(advance);
        }
    };

    frame = requestAnimationFrame(advance);

    return () => cancelAnimationFrame(frame);
}

/**
 * 换上页面定格的一段，`span` 为空时撤掉：整页内容粘住的位置与垫在它下面的空白写在 `<html>` 上，样式见 `Trail.astro`。
 *
 * 页面已经滚过定格的位置时，粘住的位移一变，视口里的内容会跟着跳：换完再把页面滚到视口顶边仍是原来那个 y 的位置。
 * 浏览器恢复的滚动距离还原样留着时（见 `restored`）让它留着：它是上一次装着定格时记下的，留着它页面才回到原处。
 */
function pin(root: HTMLElement, span: readonly [number, number] | undefined): void {
    const page = document.documentElement;

    // 换之前视口顶边的 y 与滚动的距离
    const top = -root.getBoundingClientRect().top;
    const distance = scrollY;

    // 恢复的滚动距离顶在页面的尽头时，原来的位置还在更远的地方、没能恢复到：照常让视口里的内容不动
    const kept = restored && scrollY < page.scrollHeight - page.clientHeight - 1;

    restored = false;

    // 粘住的位置与空白的长度写在 `<html>` 上，撤掉时清掉
    if (span) {
        page.style.setProperty('--trail-pin-top', `${-span[0]}px`);
        page.style.setProperty('--trail-pin-length', `${span[1] - span[0]}px`);
        page.dataset.trailPin = '';
    } else {
        page.style.removeProperty('--trail-pin-top');
        page.style.removeProperty('--trail-pin-length');
        delete page.dataset.trailPin;
    }

    // 恢复的滚动距离留着：WebKit 的滚动锚定为了让视口里的内容不动，会跟着这次换定格把它改掉，改了就滚回去
    if (kept) {
        if (scrollY !== distance) {
            scrollTo({ top: distance, behavior: 'instant' });
        }

        return;
    }

    // 视口顶边的 y 变了：滚到它仍是原来那个 y 的位置，定格之后的位置要多滚过定格的一段
    if (-root.getBoundingClientRect().top !== top) {
        scrollTo({
            top: span && top > span[0] ? top + span[1] - span[0] : top,
            behavior: 'instant',
        });
    }
}

/** 把画框交还给它自己：去掉接管的标记，清掉写上的两个数。 */
function handBack(frame: HTMLElement): void {
    frame.removeAttribute('data-driven');
    frame.style.removeProperty('--pry');
    frame.style.removeProperty('--swap');
}

/**
 * 量出排路线要用的页面布局；首页缺了哪一块时返回空，页面保持静止。
 *
 * 位置都量成页面坐标：小幽灵的容器 `root` 在原点上，页面定格时跟着整页内容粘在视口上，量到的不随滚动的距离变。
 */
function measure(root: HTMLElement): TrailLayout | undefined {
    const content = root.closest(contentSelector);

    // 视口顶边的 y：量到的位置加上它就是页面坐标
    const top = -root.getBoundingClientRect().top;
    const box = (target: Element): Box => boxOf(target, top);

    const one = (selector: string): Box | undefined => {
        const found = document.querySelector(selector);

        return found ? box(found) : undefined;
    };

    const hero = one('.hero .app-icon');
    const headline = one('.hero h1');

    const window = one('.sd-window');
    const server = one('[data-art="server"]');
    const reveal = one('[data-art="reveal"]');
    const revealTitle = document
        .querySelector('[data-art="reveal"]')
        ?.closest('.feature')
        ?.querySelector('h3');

    const armful = one('.closing [data-art]');
    const title = one('.closing h2');

    const frame = document.querySelector(frameSelector);

    const heading = union(
        ['.hero .name', '.hero h1', '.hero .tagline'].flatMap((selector) => one(selector) ?? []),
    );

    const column = union([...document.querySelectorAll('.diagram, .point, .feature')].map(box));

    if (!hero || !headline || !window || !server || !reveal || !revealTitle || !armful || !title) {
        return undefined;
    }

    if (!content || !heading || !column) {
        return undefined;
    }

    const height = document.documentElement.clientHeight;
    const page = content.getBoundingClientRect().height;
    const grip = one(gripSelector);

    // 完全掰开时缝宽占画框宽度的比例写在画框的样式里
    const gap = frame ? Number(getComputedStyle(frame).getPropertyValue('--pry-gap')) : 0;

    // 画框上面那一段介绍的配图是单独一张整窗截图时，幽灵能藏在它背后下到画框
    const above = frame?.closest('.feature')?.previousElementSibling;
    const shots = above?.matches('.feature')
        ? [...above.querySelectorAll('.media .spooky-screenshot')]
        : [];

    const [shot] = shots;
    const cover =
        shot && shots.length === 1 && shot.matches('[data-frame="window"]')
            ? box(shot)
            : undefined;

    return {
        width: document.documentElement.clientWidth,
        height,
        header: document.querySelector('header.header')?.getBoundingClientRect().bottom ?? 0,
        end: Math.max(page - height, 0),
        column: { left: column.left, right: column.right },
        hero,
        heading,
        headline,
        window,

        // 那一行一直伸到窗口右边时，小手扒在它的右端
        ...(grip && grip.right >= window.right - 2 ? { grip: (grip.top + grip.bottom) / 2 } : {}),
        server,
        media: [...document.querySelectorAll('.feature .media')].map(box).toSorted((a, b) => a.top - b.top),
        reveal,
        revealTitle: box(revealTitle),

        // 画框自己的范围不随掰开变
        ...(frame ? { frame: { ...box(frame), gap, ...(cover ? { cover } : {}) } } : {}),
        armful,
        title,
        blocks: [...document.querySelectorAll(blockSelector)].map(box),
    };
}

/** 由 JSON 里的画取出排路线要用的尺寸；小手的位置由搭好的画量出。 */
function metricsOf(art: TrailArt, paw: SVGSVGElement | undefined): TrailMetrics {
    const { offset, width, viewBox, cherry } = art.branch;

    return {
        unit: art.unit,
        anchors: art.anchors,
        hideEdge: art.size[0] / 2 - art.paw.edge,
        pawDrop: pawDrop(art, paw),
        branchReach: offset[0] + width,
        branchSpan: [offset[1], offset[1] + (width * viewBox[3]) / viewBox[2]],
        cherry,
    };
}

/** 姿势原大时，小手成品那一层的中心比画面正中低多少 px。 */
function pawDrop(art: TrailArt, paw: SVGSVGElement | undefined): number {
    const layer = paw?.querySelector<SVGGElement>('g[data-layer="paw"]');

    if (!layer) {
        return 0;
    }

    const box = layer.getBBox();
    const [, top, width, height] = art.paw.viewBox;

    return (box.y + box.height / 2 - (top + height / 2)) * (art.size[0] / width);
}

/** 屏幕上的一段位移换进外层自身的坐标：外层转过 `roll` 度、缩放到 `scale`，里层按换出的量平移，落到屏幕上正好是这一段。 */
function local(dx: number, dy: number, roll: number, scale: number): [number, number] {
    const radians = (roll * Math.PI) / 180;
    const cos = Math.cos(radians);
    const sin = Math.sin(radians);

    return [(dx * cos + dy * sin) / scale, (dy * cos - dx * sin) / scale];
}

/** 弹簧带着倾角朝目标走过这么多秒；离目标与速度都足够小时停在目标上。返回它是否还在动。 */
function pull(channel: Channel, target: number, seconds: number): boolean {
    [channel.value, channel.speed] = spring(
        channel.value,
        channel.speed,
        target,
        seconds,
        leanSpring.omega,
        leanSpring.zeta,
    );

    if (Math.abs(channel.value - target) > 0.01 || Math.abs(channel.speed) > 0.01) {
        return true;
    }

    channel.value = target;
    channel.speed = 0;

    return false;
}

/** 元素在页面坐标里的范围；`top` 是视口顶边的 y。 */
function boxOf(target: Element, top: number): Box {
    const rect = target.getBoundingClientRect();

    return {
        left: rect.left,
        top: rect.top + top,
        right: rect.right,
        bottom: rect.bottom + top,
    };
}

/** 几块矩形合起来的范围；一块都没有时返回空。 */
function union(boxes: readonly Box[]): Box | undefined {
    if (boxes.length === 0) {
        return undefined;
    }

    return {
        left: Math.min(...boxes.map(({ left }) => left)),
        top: Math.min(...boxes.map(({ top }) => top)),
        right: Math.max(...boxes.map(({ right }) => right)),
        bottom: Math.max(...boxes.map(({ bottom }) => bottom)),
    };
}

/** 设上或去掉 `<html>` 上的一个开关，值没变时不碰。 */
function flag(root: HTMLElement, name: string, on: boolean): void {
    if ((name in root.dataset) === on) {
        return;
    }

    if (on) {
        root.dataset[name] = '';
    } else {
        delete root.dataset[name];
    }
}
