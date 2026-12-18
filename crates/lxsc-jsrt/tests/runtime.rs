use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use lxsc_jsrt::{
    CallGate, CallOptions, Callbacks, Environment, GateConfig, JsError, RuntimeOptions, Script,
};
use lxsc_plugin_sdk::{OutboundClient, proto::NetworkConfig};
use serde_json::{Value, json};

const PRELUDE: &str = include_str!("../../../plugins/sources/lx/assets/prelude.js");

fn options() -> RuntimeOptions {
    RuntimeOptions {
        gate: CallGate::new(GateConfig {
            max_running: 8,
            max_queued: 32,
        })
        .unwrap(),
        ..RuntimeOptions::default()
    }
}

async fn environment(options: RuntimeOptions, callbacks: Callbacks) -> Environment {
    Environment::new(
        OutboundClient::new(&NetworkConfig {
            allow_private: true,
            ..NetworkConfig::default()
        })
        .unwrap(),
        options,
        callbacks,
    )
    .await
    .unwrap()
}

async fn with_prelude() -> Environment {
    let env = environment(options(), Callbacks::default()).await;
    env.evaluate("prelude.js", PRELUDE, CallOptions::default())
        .await
        .unwrap();
    env
}

async fn expression(env: &Environment, expression: &str) -> Result<Value, JsError> {
    env.evaluate(
        "probe.js",
        format!("globalThis.__probe = () => ({expression}\n)"),
        CallOptions::default(),
    )
    .await?;
    env.call(
        "__probe",
        vec![],
        CallOptions::with_timeout(Duration::from_secs(2)),
    )
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn json参数与原生异步返回值跨线程传递() {
    let env = with_prelude().await;
    env.evaluate("functions.js", "globalThis.combine = async (a, b) => { await Promise.resolve(); return {a, b}; }; globalThis.nothing = () => undefined;", CallOptions::default()).await.unwrap();
    let clone = env.clone();
    let result = tokio::spawn(async move {
        clone
            .call(
                "combine",
                vec![json!({"中文":[1,true,null]}), json!("参数")],
                CallOptions::default(),
            )
            .await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(result, json!({"a":{"中文":[1,true,null]},"b":"参数"}));
    assert_eq!(
        env.call("nothing", vec![], CallOptions::default())
            .await
            .unwrap(),
        Value::Null
    );
    assert!(
        expression(&env, "(() => { const v = {}; v.self = v; return v })()")
            .await
            .is_err()
    );
    env.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 单额度无队列初始化与成功失败调用回包后均可立即连调() {
    let env = environment(
        RuntimeOptions {
            gate: CallGate::new(GateConfig {
                max_running: 1,
                max_queued: 0,
            })
            .unwrap(),
            ..RuntimeOptions::default()
        },
        Callbacks::default(),
    )
    .await;
    for value in 0..128 {
        env.load_scripts(
            vec![Script::new(
                "连调.js",
                "globalThis.echo = async value => value; globalThis.fail = async () => { throw new Error('预期失败'); };",
            )],
            CallOptions::default(),
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            env.call("echo", vec![json!(value)], CallOptions::default())
                .await
                .unwrap(),
            json!(value)
        );
        for function in ["fail", "missing"] {
            let error = env
                .call(function, vec![], CallOptions::default())
                .await
                .unwrap_err();
            assert_ne!(error, JsError::Busy, "正常失败不得误报并发已满");
            assert_eq!(
                env.call("echo", vec![json!(value)], CallOptions::default())
                    .await
                    .unwrap(),
                json!(value)
            );
        }
        let error = env
            .evaluate("语法错误.js", "}", CallOptions::default())
            .await
            .unwrap_err();
        assert_ne!(error, JsError::Busy);
    }
    env.close().await.unwrap();
}

#[tokio::test]
async fn 定时器参数清除重复执行与微任务顺序() {
    let env = with_prelude().await;
    let result = expression(
        &env,
        r#"new Promise(resolve => {
        const seen = []; let n = 0;
        queueMicrotask(() => seen.push('micro'));
        Promise.resolve().then(() => seen.push('promise'));
        const gone = setTimeout(() => seen.push('gone'), 1); clearTimeout(gone);
        const immediate = setImmediate(() => seen.push('goneImmediate')); clearImmediate(immediate);
        setImmediate((a, b) => seen.push(a + b), 'im', 'mediate');
        const repeated = setInterval((v) => {
            seen.push(v + ++n);
            if (n === 3) { clearInterval(repeated); setTimeout(() => resolve(seen), 3); }
        }, 4, 'interval');
    })"#,
    )
    .await
    .unwrap();
    assert_eq!(
        result,
        json!([
            "micro",
            "promise",
            "immediate",
            "interval1",
            "interval2",
            "interval3"
        ])
    );
    env.close().await.unwrap();
}

#[tokio::test]
async fn 初始化事件与日志回调及后台定时器() {
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let logs = seen.clone();
    let alerts = seen.clone();
    let inited = seen.clone();
    let env = environment(
        options(),
        Callbacks {
            log: Some(Arc::new(move |level, msg| {
                logs.lock().unwrap().push(format!("{level}:{msg}"))
            })),
            inited: Some(Arc::new(move |msg| {
                inited.lock().unwrap().push(format!("inited:{msg}"))
            })),
            update_alert: Some(Arc::new(move |msg| {
                alerts.lock().unwrap().push(format!("alert:{msg}"))
            })),
        },
    )
    .await;
    let ready = env
        .load_scripts(
            vec![
                Script::new("prelude.js", PRELUDE),
                Script::new(
                    "init.js",
                    r#"
        globalThis.background = 0;
        console.info('%s %d %j', '测试', 42, {ok:true});
        lx.send('updateAlert', {log:'有更新'});
        setTimeout(() => lx.send('inited', {sources:{wy:['320k']}}), 5);
        setTimeout(() => { background = 1; }, 25);
    "#,
                ),
            ],
            CallOptions::default(),
            Some(Duration::from_secs(1)),
        )
        .await
        .unwrap();
    assert_eq!(ready.unwrap()["sources"], json!({"wy":["320k"]}));
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(expression(&env, "background").await.unwrap(), 1);
    let seen = seen.lock().unwrap().clone();
    assert!(seen.iter().any(|v| v == "info:测试 42 {\"ok\":true}"));
    assert!(seen.iter().any(|v| v == "alert:{\"log\":\"有更新\"}"));
    assert!(seen.iter().any(|v| v.starts_with("inited:")));
    env.close().await.unwrap();
}

#[tokio::test]
async fn 死循环被截止时间中断且旧定时器不进入后续调用() {
    let env = with_prelude().await;
    env.evaluate("loop.js", "globalThis.late = 0; globalThis.loop = () => { setTimeout(() => late++, 10); while(true) {} };", CallOptions::default()).await.unwrap();
    assert_eq!(
        env.call(
            "loop",
            vec![],
            CallOptions::with_timeout(Duration::from_millis(40))
        )
        .await
        .unwrap_err(),
        JsError::Timeout
    );
    assert_eq!(expression(&env, "6 * 7").await.unwrap(), 42);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(expression(&env, "late").await.unwrap(), 0);
    env.close().await.unwrap();
}

#[tokio::test]
async fn 微任务死循环被中断后队列会排空() {
    let env = with_prelude().await;
    env.evaluate(
        "microloop.js",
        r#"
        globalThis.value = 0;
        globalThis.loop = () => {
            Promise.resolve().then(() => { while(true) {} });
            Promise.resolve().then(() => { setTimeout(() => value = 99, 1); });
            return new Promise(() => {});
        };
        globalThis.next = () => { value = 42; return value; };
    "#,
        CallOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(
        env.call(
            "loop",
            vec![],
            CallOptions::with_timeout(Duration::from_millis(30))
        )
        .await
        .unwrap_err(),
        JsError::Timeout
    );
    assert_eq!(
        env.call("next", vec![], CallOptions::default())
            .await
            .unwrap(),
        42
    );
    tokio::time::sleep(Duration::from_millis(25)).await;
    assert_eq!(expression(&env, "value").await.unwrap(), 42);
    env.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 并发原生await派生资源按宏任务归属且取消互不影响() {
    let env = with_prelude().await;
    env.evaluate(
        "concurrent.js",
        r#"
        globalThis.done = [];
        globalThis.work = async (name, ms) => {
            await new Promise(resolve => setTimeout(resolve, ms));
            await new Promise(resolve => setTimeout(resolve, 10));
            done.push(name); return name;
        };
    "#,
        CallOptions::default(),
    )
    .await
    .unwrap();
    let first = env.call(
        "work",
        vec![json!("慢"), json!(150)],
        CallOptions::with_timeout(Duration::from_millis(40)),
    );
    let second = env.call(
        "work",
        vec![json!("快"), json!(70)],
        CallOptions::with_timeout(Duration::from_secs(2)),
    );
    let (first, second) = tokio::join!(first, second);
    assert_eq!(first.unwrap_err(), JsError::Timeout);
    assert_eq!(second.unwrap(), "快");
    tokio::time::sleep(Duration::from_millis(160)).await;
    assert_eq!(expression(&env, "done").await.unwrap(), json!(["快"]));
    env.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 丢弃future会中断执行而取消其它等待调用不误伤当前js() {
    let (send, mut recv) = tokio::sync::mpsc::unbounded_channel();
    let env = environment(
        options(),
        Callbacks {
            log: Some(Arc::new(move |_, message| {
                let _ = send.send(message.to_owned());
            })),
            ..Callbacks::default()
        },
    )
    .await;
    env.evaluate("abort.js", r#"
        globalThis.loop = () => { __host.log('info', 'loop'); while(true) {} };
        globalThis.wait = () => new Promise(() => {});
        globalThis.burn = () => { __host.log('info', 'burn'); const until = Date.now() + 80; while(Date.now() < until) {} return 42; };
    "#, CallOptions::default()).await.unwrap();
    let running = tokio::spawn({
        let env = env.clone();
        async move { env.call("loop", vec![], CallOptions::default()).await }
    });
    assert_eq!(recv.recv().await.as_deref(), Some("loop"));
    running.abort();
    let _ = running.await;
    assert_eq!(expression(&env, "42").await.unwrap(), 42);
    let waiting = tokio::spawn({
        let env = env.clone();
        async move { env.call("wait", vec![], CallOptions::default()).await }
    });
    let burn = tokio::spawn({
        let env = env.clone();
        async move {
            env.call(
                "burn",
                vec![],
                CallOptions::with_timeout(Duration::from_secs(1)),
            )
            .await
        }
    });
    assert_eq!(recv.recv().await.as_deref(), Some("burn"));
    waiting.abort();
    let _ = waiting.await;
    assert_eq!(burn.await.unwrap().unwrap(), 42);
    env.close().await.unwrap();
}

#[tokio::test]
async fn 高频后台interval不能饿死新的js调用() {
    let env = with_prelude().await;
    env.evaluate("busy-timer.js",r#"
        globalThis.timer = setInterval(() => { const end = Date.now()+2; while(Date.now()<end) {} },1);
        globalThis.answer = () => { clearInterval(timer); return 42; };
    "#,CallOptions::default()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(
        env.call(
            "answer",
            vec![],
            CallOptions::with_timeout(Duration::from_millis(300))
        )
        .await
        .unwrap(),
        42
    );
    env.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 环境关闭会立即取消全局闸中排队的调用() {
    let gate = CallGate::new(GateConfig {
        max_running: 1,
        max_queued: 2,
    })
    .unwrap();
    let (signal, mut signals) = tokio::sync::mpsc::unbounded_channel();
    let first = environment(
        RuntimeOptions {
            gate: gate.clone(),
            ..options()
        },
        Callbacks {
            log: Some(Arc::new(move |_, _| {
                let _ = signal.send(());
            })),
            ..Callbacks::default()
        },
    )
    .await;
    let second = environment(
        RuntimeOptions {
            gate: gate.clone(),
            ..options()
        },
        Callbacks::default(),
    )
    .await;
    first
        .evaluate(
            "wait.js",
            "globalThis.wait = () => { __host.log('info','开始'); return new Promise(() => {}); };",
            CallOptions::default(),
        )
        .await
        .unwrap();
    second
        .evaluate(
            "answer.js",
            "globalThis.answer = () => 42;",
            CallOptions::default(),
        )
        .await
        .unwrap();
    let running = tokio::spawn({
        let first = first.clone();
        async move { first.call("wait", vec![], CallOptions::default()).await }
    });
    signals.recv().await.unwrap();
    let queued = tokio::spawn({
        let second = second.clone();
        async move { second.call("answer", vec![], CallOptions::default()).await }
    });
    while gate.snapshot().queued != 1 {
        tokio::task::yield_now().await;
    }
    second.close().await.unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(1), queued)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err(),
        JsError::Closed
    );
    assert_eq!(gate.snapshot().queued, 0);
    assert_eq!(gate.snapshot().running, 1);
    first.close().await.unwrap();
    assert_eq!(running.await.unwrap().unwrap_err(), JsError::Closed);
}

#[tokio::test]
async fn 成功返回也会取消无人等待的定时器() {
    let env = with_prelude().await;
    env.evaluate("orphan.js", "globalThis.orphan = 0; globalThis.work = () => { setTimeout(() => orphan++, 10); return 42; };", CallOptions::default()).await.unwrap();
    assert_eq!(
        env.call("work", vec![], CallOptions::default())
            .await
            .unwrap(),
        42
    );
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(expression(&env, "orphan").await.unwrap(), 0);
    env.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 全局执行排队闸和环境关闭会归还额度() {
    let gate = CallGate::new(GateConfig {
        max_running: 1,
        max_queued: 1,
    })
    .unwrap();
    let env = environment(
        RuntimeOptions {
            gate: gate.clone(),
            ..options()
        },
        Callbacks::default(),
    )
    .await;
    env.evaluate(
        "pending.js",
        "globalThis.pending = () => new Promise(() => {});",
        CallOptions::default(),
    )
    .await
    .unwrap();
    // 初始化回包早于工作线程丢弃 Permit，不能把旧 running 误认作第一个挂起调用。
    tokio::time::timeout(Duration::from_secs(2), async {
        while gate.snapshot().running != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let first = tokio::spawn({
        let env = env.clone();
        async move { env.call("pending", vec![], CallOptions::default()).await }
    });
    while gate.snapshot().running != 1 {
        tokio::task::yield_now().await;
    }
    let second = tokio::spawn({
        let env = env.clone();
        async move {
            env.call(
                "pending",
                vec![],
                CallOptions::with_timeout(Duration::from_millis(50)),
            )
            .await
        }
    });
    while gate.snapshot().queued != 1 {
        tokio::task::yield_now().await;
    }
    assert_eq!(
        env.call("pending", vec![], CallOptions::default())
            .await
            .unwrap_err(),
        JsError::Busy
    );
    assert_eq!(second.await.unwrap().unwrap_err(), JsError::Timeout);
    assert_eq!(gate.snapshot().queued, 0);
    tokio::time::timeout(Duration::from_secs(2), env.close())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.await.unwrap().unwrap_err(), JsError::Closed);
    assert_eq!(gate.snapshot().running, 0);
    assert_eq!(
        env.call("pending", vec![], CallOptions::default())
            .await
            .unwrap_err(),
        JsError::Closed
    );
}

#[tokio::test]
async fn 内存与栈限制不会破坏环境复用() {
    let env = environment(
        RuntimeOptions {
            memory_limit: 2 * 1024 * 1024,
            stack_limit: 128 * 1024,
            ..options()
        },
        Callbacks::default(),
    )
    .await;
    let oom = expression(&env, "new ArrayBuffer(64 * 1024 * 1024)")
        .await
        .unwrap_err();
    assert!(
        format!("{oom}").to_lowercase().contains("out of memory"),
        "{oom}"
    );
    let stack = expression(
        &env,
        "(() => { function f() { return 1 + f() } return f() })()",
    )
    .await
    .unwrap_err();
    let stack = format!("{stack}").to_lowercase();
    assert!(
        stack.contains("stack") || stack.contains("recursion"),
        "{stack}"
    );
    assert_eq!(expression(&env, "42").await.unwrap(), 42);
    env.close().await.unwrap();
}

#[tokio::test]
async fn require只允许白名单且没有原生回落或原型键旁路() {
    let env = environment(options(), Callbacks::default()).await;
    env.evaluate(
        "native.js",
        "globalThis.escaped = 0; globalThis.require = () => { escaped++; return {}; };",
        CallOptions::default(),
    )
    .await
    .unwrap();
    env.evaluate("prelude.js", PRELUDE, CallOptions::default())
        .await
        .unwrap();
    let result = expression(&env, r#"(() => {
        for (const name of ['fs','path','http','./secret.js','/etc/passwd','constructor','toString','__proto__']) {
            try { require(name); return false; } catch(e) { if (!e.message.includes('Cannot find module')) return false; }
        }
        return escaped === 0 && require('node:buffer').Buffer === Buffer
            && require('url').URL === URL && require('console') === console
            && require('process') === process && typeof require('iconv-lite').decode === 'function';
    })()"#).await.unwrap();
    assert_eq!(result, true);
    env.close().await.unwrap();
}

#[tokio::test]
async fn url和查询参数的编码迭代及双向同步() {
    let env = with_prelude().await;
    let result = expression(&env, r#"(() => {
        const u = new URL('../音乐?x=1&x=2', 'https://user:pass@例子.测试:8443/a/b');
        const params = u.searchParams; params.append('中文', '空 格+'); params.delete('x', '1');
        const first = u.href;
        u.search = '?y=%FF&z=%zz';
        const values = Array.from(params);
        u.port = '443'; u.hash = '片段';
        const q = new URLSearchParams([['b','2'],['a','1'],['a','3']]); q.sort(); q.set('a','4');
        return {first, values, href:u.href, origin:u.origin, q:String(q), size:q.size,
            invalid:URL.canParse('not an absolute url'), legacy:require('url').resolve('https://example.test/a/b','../c')};
    })()"#).await.unwrap();
    assert_eq!(
        result["first"],
        "https://user:pass@xn--fsqu00a.xn--0zwm56d:8443/%E9%9F%B3%E4%B9%90?x=2&%E4%B8%AD%E6%96%87=%E7%A9%BA+%E6%A0%BC%2B"
    );
    assert_eq!(result["values"], json!([["y", "�"], ["z", "%zz"]]));
    assert_eq!(result["origin"], "https://xn--fsqu00a.xn--0zwm56d");
    assert_eq!(result["q"], "a=4&b=2");
    assert_eq!(result["size"], 2);
    assert_eq!(result["invalid"], false);
    assert_eq!(result["legacy"], "https://example.test/c");
    env.close().await.unwrap();
}
