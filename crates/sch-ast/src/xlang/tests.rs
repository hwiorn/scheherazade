use super::*;
use crate::ts_language_for;
use tree_sitter::Parser;

fn sites(lang: &str, source: &str) -> Vec<(String, String)> {
    let root_tree = ts_language_for(lang).map(|l| {
        let mut p = Parser::new();
        p.set_language(&l).unwrap();
        p.parse(source, None).unwrap()
    });
    extract_call_sites(lang, source, root_tree.as_ref().map(|t| t.root_node()))
        .into_iter()
        .map(|s| (s.method, s.path))
        .collect()
}

fn one(lang: &str, source: &str) -> (String, String) {
    let mut found = sites(lang, source);
    assert_eq!(found.len(), 1, "expected one call site, got {found:?}");
    found.remove(0)
}

fn pair(m: &str, p: &str) -> (String, String) {
    (m.into(), p.into())
}

#[test]
fn js_fetch_forms() {
    assert_eq!(
        one(
            "typescript",
            "function f(id){ return fetch('/api/users/' + id); }"
        ),
        pair("GET", "/api/users/{param}")
    );
    assert_eq!(
        one(
            "typescript",
            "function f(id){ return fetch(`/api/users/${id}/posts`); }"
        ),
        pair("GET", "/api/users/{param}/posts")
    );
    assert_eq!(
        one(
            "javascript",
            "function f(){ fetch('/api/orders', { method: 'POST', body: x }); }"
        ),
        pair("POST", "/api/orders")
    );
    assert_eq!(
        one(
            "javascript",
            "function f(m){ fetch('/api/orders', { method: m }); }"
        ),
        pair("ANY", "/api/orders")
    );
}

#[test]
fn js_axios_jquery_ky_xhr_and_instances() {
    assert_eq!(
        one(
            "typescript",
            "function f(){ axios.delete(`/api/items/${id}`); }"
        ),
        pair("DELETE", "/api/items/{param}")
    );
    assert_eq!(
        one(
            "typescript",
            "function f(){ axios({ url: '/api/a', method: 'put' }); }"
        ),
        pair("PUT", "/api/a")
    );
    assert_eq!(
        one(
            "javascript",
            "function f(){ $.ajax({ url: '/api/b', type: 'POST' }); }"
        ),
        pair("POST", "/api/b")
    );
    assert_eq!(
        one("javascript", "function f(){ $.getJSON('/api/c'); }"),
        pair("GET", "/api/c")
    );
    assert_eq!(
        one("typescript", "function f(){ ky.post('/api/d'); }"),
        pair("POST", "/api/d")
    );
    assert_eq!(
        one(
            "javascript",
            "function f(){ const x = new XMLHttpRequest(); x.open('GET', '/api/e'); }"
        ),
        pair("GET", "/api/e")
    );
    assert_eq!(
        one(
            "typescript",
            "class S { constructor(private http: HttpClient){} list(){ return this.http.get('/api/f'); } }"
        ),
        pair("GET", "/api/f")
    );
    assert_eq!(
        one(
            "typescript",
            "const api = axios.create({ baseURL: '/api/v1' });\nfunction f(){ return api.get('/users'); }"
        ),
        pair("GET", "/api/v1/users")
    );
}

#[test]
fn js_constants_and_base_prefix() {
    let src = "const API = '/api';\nconst USERS = API + '/users';\nfunction f(id){ return fetch(USERS + '/' + id); }";
    assert_eq!(one("typescript", src), pair("GET", "/api/users/{param}"));
    let src = "function f(){ return fetch(this.serverUrl + '/api/ping'); }";
    assert_eq!(one("typescript", src), pair("GET", "/{param}/api/ping"));
}

#[test]
fn js_negatives() {
    assert!(
        sites(
            "typescript",
            "function f(){ const m = new Map(); return m.get('/api/x'); }"
        )
        .is_empty()
    );
    assert!(sites("typescript", "function f(u){ return fetch(u); }").is_empty());
    assert!(sites("typescript", "function f(a,b){ return fetch(a + b); }").is_empty());
    assert!(sites("typescript", "function f(){ return cache.get('/api/x'); }").is_empty());
    assert!(
        sites(
            "javascript",
            "function f(){ return fetch('https://example.com'); }"
        )
        .is_empty()
    );
}

#[test]
fn python_requests_httpx_aiohttp_urllib() {
    assert_eq!(
        one(
            "python",
            "import requests\ndef f(i):\n    return requests.get(f'/api/users/{i}')\n"
        ),
        pair("GET", "/api/users/{param}")
    );
    assert_eq!(
        one(
            "python",
            "import requests as r\ndef f():\n    return r.post('http://svc/api/orders', json={})\n"
        ),
        pair("POST", "/api/orders")
    );
    assert_eq!(
        one(
            "python",
            "import httpx\ndef f(i):\n    return httpx.request('DELETE', '/api/x/{}'.format(i))\n"
        ),
        pair("DELETE", "/api/x/{param}")
    );
    assert_eq!(
        one(
            "python",
            "import httpx\ndef f():\n    c = httpx.Client()\n    return c.put(url='/api/y')\n"
        ),
        pair("PUT", "/api/y")
    );
    assert_eq!(
        one(
            "python",
            "import aiohttp\nasync def f():\n    async with aiohttp.ClientSession() as s:\n        return await s.get('/api/z')\n"
        ),
        pair("GET", "/api/z")
    );
    assert_eq!(
        one(
            "python",
            "import urllib.request\ndef f():\n    return urllib.request.urlopen('/api/u')\n"
        ),
        pair("GET", "/api/u")
    );
    let src = "import requests\nBASE = '/api'\ndef f(i):\n    return requests.get(BASE + '/items/' + str(i))\n";
    assert_eq!(one("python", src), pair("GET", "/api/items/{param}"));
}

#[test]
fn python_negatives() {
    assert!(
        sites(
            "python",
            "import requests\ndef f(d):\n    return d.get('/api/x')\n"
        )
        .is_empty()
    );
    assert!(
        sites(
            "python",
            "import requests\ndef f(u):\n    return requests.get(u)\n"
        )
        .is_empty()
    );
    assert!(
        sites(
            "python",
            "import requests\ndef f(b):\n    return requests.get(f'{b}')\n"
        )
        .is_empty()
    );
    assert!(
        sites(
            "python",
            "def f(requests):\n    return requests.get('/api/x')\n"
        )
        .is_empty()
    );
}

#[test]
fn go_net_http() {
    let hdr = "package main\nimport \"net/http\"\n";
    assert_eq!(
        one("go", &format!("{hdr}func f(){{ http.Get(\"/api/a\") }}")),
        pair("GET", "/api/a")
    );
    assert_eq!(
        one(
            "go",
            &format!("{hdr}func f(id string){{ http.Post(\"/api/u/\" + id, \"x\", nil) }}")
        ),
        pair("POST", "/api/u/{param}")
    );
    assert_eq!(
        one(
            "go",
            &format!("{hdr}func f(){{ http.NewRequest(http.MethodDelete, \"/api/d\", nil) }}")
        ),
        pair("DELETE", "/api/d")
    );
    assert_eq!(
        one(
            "go",
            &format!(
                "{hdr}func f(ctx context.Context){{ http.NewRequestWithContext(ctx, \"PUT\", fmt.Sprintf(\"/api/p/%d\", 3), nil) }}"
            )
        ),
        pair("PUT", "/api/p/{param}")
    );
    assert_eq!(
        one(
            "go",
            &format!("{hdr}func f(){{ c := &http.Client{{}}; c.Get(\"/api/c\") }}")
        ),
        pair("GET", "/api/c")
    );
    assert!(
        sites(
            "go",
            "package main\nimport \"other/http\"\nfunc f(){ http.Get(\"/api/a\") }"
        )
        .is_empty()
    );
    assert!(sites("go", &format!("{hdr}func f(u string){{ http.Get(u) }}")).is_empty());
}

#[test]
fn rust_reqwest_ureq_hyper() {
    assert_eq!(
        one("rust", "fn f() { reqwest::blocking::get(\"/api/r\"); }"),
        pair("GET", "/api/r")
    );
    assert_eq!(
        one(
            "rust",
            "fn f(id: u32) { ureq::post(&format!(\"/api/u/{}\", id)).call(); }"
        ),
        pair("POST", "/api/u/{}")
    );
    assert_eq!(
        one(
            "rust",
            "fn f(c: reqwest::Client) { c.delete(\"http://svc/api/x/42\").send(); }"
        ),
        pair("DELETE", "/api/x/42")
    );
    assert_eq!(
        one(
            "rust",
            "fn f() { hyper::Request::builder().method(\"PUT\").uri(\"/api/h\"); }"
        ),
        pair("PUT", "/api/h")
    );
    assert!(
        sites(
            "rust",
            "use reqwest;\nfn f(m: &HashMap<String,u8>) { m.get(\"key\"); }"
        )
        .is_empty()
    );
    assert!(
        sites(
            "rust",
            "fn f(m: &HashMap<String,u8>) { m.get(\"/not/http\"); }"
        )
        .is_empty()
    );
}

#[test]
fn ruby_clients() {
    assert_eq!(
        one(
            "ruby",
            "def f(id)\n  Faraday.get(\"/api/users/#{id}\")\nend\n"
        ),
        pair("GET", "/api/users/{param}")
    );
    assert_eq!(
        one(
            "ruby",
            "def f\n  HTTParty.post('/api/orders', body: {})\nend\n"
        ),
        pair("POST", "/api/orders")
    );
    assert_eq!(
        one(
            "ruby",
            "def f\n  conn = Faraday.new\n  conn.delete('/api/x')\nend\n"
        ),
        pair("DELETE", "/api/x")
    );
    assert_eq!(
        one("ruby", "def f\n  Net::HTTP::Get.new('/api/n')\nend\n"),
        pair("GET", "/api/n")
    );
    assert!(sites("ruby", "def f(h)\n  h.get('/api/x')\nend\n").is_empty());
}

#[test]
fn java_kotlin_clients() {
    assert_eq!(
        one(
            "java",
            "class A { void f(int id){ restTemplate.getForObject(\"/api/users/\" + id, User.class); } }"
        ),
        pair("GET", "/api/users/{param}")
    );
    assert_eq!(
        one(
            "java",
            "class A { void f(){ restTemplate.postForEntity(\"/api/orders\", o, R.class); } }"
        ),
        pair("POST", "/api/orders")
    );
    assert_eq!(
        one(
            "java",
            "class A { void f(){ restTemplate.exchange(\"/api/x\", HttpMethod.PATCH, e, R.class); } }"
        ),
        pair("PATCH", "/api/x")
    );
    assert_eq!(
        one(
            "kotlin",
            "class A { fun f(id: Int) = webClient.get().uri(\"/api/w/$id\").retrieve() }"
        ),
        pair("GET", "/api/w/{param}")
    );
    assert_eq!(
        one(
            "java",
            "class A { void f(){ new Request.Builder().url(\"/api/ok\").post(body).build(); } }"
        ),
        pair("POST", "/api/ok")
    );
    assert!(sites("java", "class A { void f(){ map.get(\"/api/x\"); } }").is_empty());
}

#[test]
fn hints_attach_to_innermost_function_and_drop_unowned() {
    let sym = |name: &str, kind: &str, a: usize, b: usize| SymbolRecord {
        id: 0,
        file_id: 1,
        file_path: "a.ts".into(),
        name: name.into(),
        fqname: name.into(),
        kind: kind.into(),
        signature: String::new(),
        start_line: 1,
        end_line: 1,
        byte_start: a,
        byte_end: b,
        parent_id: None,
        is_test: false,
        deprioritize_weight: 1.0,
    };
    let symbols = [sym("Outer", "class", 0, 100), sym("load", "method", 10, 50)];
    let site = |byte| CallSite {
        method: "GET".into(),
        path: "/a".into(),
        line: 3,
        byte,
    };
    let hints = into_hints(vec![site(20), site(70), site(500)], &symbols);
    assert_eq!(hints.len(), 1, "class-level and unowned sites are dropped");
    assert_eq!(hints[0].src_name, "load");
    assert_eq!(hints[0].dst_name, "GET /a@L3");
    assert_eq!(hints[0].kind, EdgeKind::HttpCall);
}
