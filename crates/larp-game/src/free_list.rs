//! Bounded free-list walk verification for guarding pool block allocation
//! against infinite cycles, out-of-bounds links, and `> 0x7FFF` sentinel wraps.

pub const NODE_BYTES: usize = 20;
pub const SIZE_AT: usize = 0xC;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Node {
    pub links: [u16; 4],
    pub size: u32,
}

impl Node {
    const FREE_NEXT: usize = 2;
    const FREE_PREVIOUS: usize = 3;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    FromHead,
    FromTail,
}

#[derive(Debug, Clone, Copy)]
pub struct FnSite {
    pub rva: usize,
    pub entry: &'static [u8],
    pub rip_relative: &'static [usize],
}

#[derive(Debug, Clone, Copy)]
pub struct FreeListSites {
    pub from_head: FnSite,
    pub from_tail: FnSite,
    pub nodes: usize,
    pub count: usize,
    pub head: usize,
    pub sentinel: usize,
    pub blocks: usize,
}

const KNOWN_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

const SITES: FreeListSites = FreeListSites {
    from_head: FnSite {
        rva: 0x262_6830,
        entry: &[0x56, 0x48, 0x83, 0xEC, 0x20],
        rip_relative: &[],
    },
    from_tail: FnSite {
        rva: 0x262_6930,
        entry: &[0x56, 0x48, 0x83, 0xEC, 0x20],
        rip_relative: &[],
    },
    nodes: 0x908_F020,
    count: 0x908_F01C,
    head: 0x908_F030,
    sentinel: 0x908_F032,
    blocks: 0x908_F040,
};

pub fn sites(blake3_hex: &str) -> Option<FreeListSites> {
    KNOWN_BUILD
        .eq_ignore_ascii_case(blake3_hex)
        .then_some(SITES)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Walk {
    Ends(Option<u16>),
    Outside { from: u16, link: u16 },
    Endless { steps: u32, last: u16 },
    Broken { node: u16, link: u16 },
}

pub fn walk(
    head: u16,
    sentinel: u16,
    count: u32,
    size: u32,
    direction: Direction,
    node: impl Fn(u16) -> Node,
) -> Walk {
    let (start, end, along) = match direction {
        Direction::FromHead => (head, sentinel, Node::FREE_NEXT),
        Direction::FromTail => (sentinel, head, Node::FREE_PREVIOUS),
    };
    let inside = |i: u16| u32::from(i) < count;
    if !inside(start) {
        return Walk::Outside {
            from: start,
            link: start,
        };
    }
    let mut at = node(start).links[along];
    if at == end {
        return Walk::Ends(None);
    }
    let mut from = start;
    for _ in 0..count {
        if !inside(at) {
            return Walk::Outside { from, link: at };
        }
        let n = node(at);
        if n.size >= size {
            return match n.links.iter().find(|&&l| l > 0x7FFF || !inside(l)) {
                Some(&link) => Walk::Broken { node: at, link },
                None => Walk::Ends(Some(at)),
            };
        }
        let next = n.links[along];
        if i32::from(next as i16) == i32::from(end) {
            return Walk::Ends(None);
        }
        (from, at) = (at, next);
    }
    Walk::Endless {
        steps: count,
        last: at,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_cycles_oob_links_and_valid_fits() {
        // Nodes: 0=head, 1=sentinel, 2=free block (size 100)
        let nodes = [
            Node { links: [0, 0, 2, 0], size: 0 },
            Node { links: [0, 0, 1, 2], size: 0 },
            Node { links: [0, 1, 1, 0], size: 100 },
        ];
        assert_eq!(
            walk(0, 1, 3, 64, Direction::FromHead, |i| nodes[i as usize]),
            Walk::Ends(Some(2))
        );
        // Cycle: node 2 links to itself
        let cycle = [
            Node { links: [0, 0, 2, 0], size: 0 },
            Node { links: [0, 0, 1, 2], size: 0 },
            Node { links: [0, 1, 2, 0], size: 16 },
        ];
        assert!(matches!(
            walk(0, 1, 3, 64, Direction::FromHead, |i| cycle[i as usize]),
            Walk::Endless { .. }
        ));
    }
}
