//! roles: who in a workspace may do what (PRD 06 section 2), as data.
//!
//! every route is added to the router together with a [`Rule`], so a route
//! cannot exist without one. the gate in `api::gate` reads the rule for the
//! matched route and the caller's [`Role`], and refuses what the role may not do.
//!
//! who has which role:
//! - the browser session that made or signed in to a workspace is its owner,
//!   recorded in the members table the first time it is used;
//! - the public demo's workspace is viewer for everyone;
//! - an invited member has the role they were invited with;
//! - an api key has scopes, never a role (checked by `api::Access`).

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Owner,
    Admin,
    Finance,
    Developer,
    Viewer,
}

impl Role {
    pub const ALL: [Role; 5] = [Role::Owner, Role::Admin, Role::Finance, Role::Developer, Role::Viewer];

    pub fn as_str(self) -> &'static str {
        match self {
            Role::Owner => "owner",
            Role::Admin => "admin",
            Role::Finance => "finance",
            Role::Developer => "developer",
            Role::Viewer => "viewer",
        }
    }

    pub fn parse(s: &str) -> Option<Role> {
        Role::ALL.into_iter().find(|r| r.as_str() == s)
    }

    fn bit(self) -> u8 {
        match self {
            Role::Owner => 1,
            Role::Admin => 2,
            Role::Finance => 4,
            Role::Developer => 8,
            Role::Viewer => 16,
        }
    }

    /// may this role invite or set `other`? owner: anyone. admin: anyone but owner
    pub fn may_grant(self, other: Role) -> bool {
        match self {
            Role::Owner => true,
            Role::Admin => other != Role::Owner,
            _ => false,
        }
    }
}

/// a set of roles
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Roles(u8);

impl Roles {
    pub const fn of(bits: u8) -> Roles {
        Roles(bits)
    }
    pub fn has(self, r: Role) -> bool {
        self.0 & r.bit() != 0
    }
    pub fn list(self) -> Vec<Role> {
        Role::ALL.into_iter().filter(|r| self.has(*r)).collect()
    }
}

/// see margin, replay, invoices: everyone
pub const EVERYONE: Roles = Roles::of(31);
/// edit drafts, rules, settings, run checks: not viewers
pub const EDITORS: Roles = Roles::of(1 | 2 | 4 | 8);
/// money: export, request a switch, issue a credit, run a replay
pub const MONEY: Roles = Roles::of(1 | 2 | 4);
/// approve an ontology, a rule, a switch, change a flag; connect or disconnect; members
pub const ADMINS: Roles = Roles::of(1 | 2);
/// create and revoke api keys
pub const KEY_ADMINS: Roles = Roles::of(1 | 2 | 8);
/// pricelab's own billing and deleting the workspace
pub const OWNER: Roles = Roles::of(1);

/// what a route needs
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rule {
    /// no workspace role: its own proof (a webhook signature, a token in the path,
    /// the sign-in flow, the server owner token) or nothing to protect
    Public(&'static str),
    /// a caller with one of these roles in the request's workspace
    Roles(Roles),
    /// these roles for a browser session or member; an api key reaches the route with its scopes instead
    Scoped(Roles),
    /// these roles, and also open on the public demo as it is today (the demo is viewer
    /// for everyone, but these few writes only touch the visitor's own view or the demo sandbox)
    RolesAndDemo(Roles),
}

impl Rule {
    /// may a caller with `role` use this route; `demo` is the public demo's workspace
    pub fn allows(self, role: Role, demo: bool) -> bool {
        match self {
            Rule::Public(_) => true,
            Rule::Roles(set) | Rule::Scoped(set) => set.has(role),
            Rule::RolesAndDemo(set) => set.has(role) || demo,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// the PRD 06 roles table, row by row
    #[test]
    fn the_role_sets_match_the_prd_table() {
        use Role::*;
        let row = |set: Roles| set.list();
        assert_eq!(row(EVERYONE), vec![Owner, Admin, Finance, Developer, Viewer], "see margin, replay, invoices");
        assert_eq!(row(MONEY), vec![Owner, Admin, Finance], "export, request a switch");
        assert_eq!(row(EDITORS), vec![Owner, Admin, Finance, Developer], "edit ontology draft, rules");
        assert_eq!(row(ADMINS), vec![Owner, Admin], "approve, connect, invite");
        assert_eq!(row(KEY_ADMINS), vec![Owner, Admin, Developer], "create and revoke api keys");
        assert_eq!(row(OWNER), vec![Owner], "delete, pricelab billing");
        assert!(Admin.may_grant(Finance) && !Admin.may_grant(Owner) && Owner.may_grant(Owner) && !Finance.may_grant(Viewer));
        assert!(Rule::RolesAndDemo(EDITORS).allows(Viewer, true) && !Rule::Roles(EDITORS).allows(Viewer, true));
    }
}
