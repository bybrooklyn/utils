//! fathom: where the space went.
mod mounts;
mod scan;
mod tree;

fn main() {
    let mut a = std::env::args().skip(1);
    let root = std::fs::canonicalize(a.next().unwrap()).unwrap();
    let mut o = scan::Options::default();
    if let Some(j) = a.next() { o.threads = j.parse().unwrap(); }
    let mut s = scan::start(&root, o).unwrap();
    s.wait();
    let el = s.began().elapsed();
    let t = s.tree.lock().unwrap();
    let (u, k) = t.trouble(0);
    println!("{:?} {:?} dirs {} nodes {} unread {} skipped {} links {}", el, t.node(0).total, t.node(0).dirs, t.nodes.len(), u.len(), k.len(), t.links.len());
}
