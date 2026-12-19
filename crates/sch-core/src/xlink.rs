//! Cross-language contract links beyond HTTP: how one side of a contract is recorded at
//! extraction time and read back at graph-rebuild time.
//!
//! Each file contributes *facts* ("this class maps table `users`", "this function calls rpc
//! `Greeter.SayHello`"). A fact is stored as an `xlink_fact` edge hint whose destination text is
//! [`encode_fact`]; the graph rebuild (`sch_graph::xlink`) pairs the facts of the two sides.
//! Contract definitions themselves (`.sql` tables, `.proto` rpcs, `.graphql` root fields) are
//! ordinary symbols of the kinds below.

/// Symbol kind of a `CREATE TABLE` in a `.sql` file.
pub const TABLE_KIND: &str = "table";
/// Symbol kind of one `rpc` of a `.proto` service; named `pkg.Service/Method`.
pub const RPC_KIND: &str = "rpc";
/// Symbol kind of a root field (`Query`, `Mutation`, `Subscription`) of a `.graphql` schema;
/// named `Type.field`.
pub const GRAPHQL_FIELD_KIND: &str = "graphql_field";

pub const FAMILY_ORM_MODEL: &str = "orm.model";
pub const FAMILY_GRPC_CLIENT: &str = "grpc.client";
pub const FAMILY_GRPC_SERVER: &str = "grpc.server";
/// A method of a type that may implement a service by its method set alone: the part is the type.
pub const FAMILY_GRPC_MEMBER: &str = "grpc.member";
pub const FAMILY_GRAPHQL_OP: &str = "gql.op";
pub const FAMILY_GRAPHQL_RESOLVER: &str = "gql.resolver";
/// A resolver bound by an explicit name (Ariadne decorator, resolver map): the field must exist.
pub const GRAPHQL_MODE_EXPLICIT: &str = "explicit";
/// A resolver guessed from a root-type class and a method name: the first candidate that is a
/// schema field wins, none is not an error.
pub const GRAPHQL_MODE_CONVENTION: &str = "convention";
pub const FAMILY_EVENT_PUBLISH: &str = "evt.pub";
pub const FAMILY_EVENT_SUBSCRIBE: &str = "evt.sub";

const SEP: char = '\u{1f}';

/// Destination text of an `xlink_fact` hint: the family, then its parts, separated by the ASCII
/// unit separator (never present in source identifiers or string literals we accept).
pub fn encode_fact(family: &str, parts: &[&str]) -> String {
    let mut out = String::from(family);
    for part in parts {
        out.push(SEP);
        out.push_str(part);
    }
    out
}

/// Inverse of [`encode_fact`]. `None` for text that is not a fact.
pub fn decode_fact(dst: &str) -> Option<(&str, Vec<&str>)> {
    let mut it = dst.split(SEP);
    let family = it.next().filter(|f| !f.is_empty() && dst.contains(SEP))?;
    Some((family, it.collect()))
}

/// The key two spellings of an rpc method share: `SayHello`, `say_hello`, `sayHello`.
/// Port of Auryn's `_norm_method` (`packages/grpc/.../stitch.py` L386-390).
pub fn normalize_rpc_method(name: &str) -> String {
    name.chars()
        .filter(|c| *c != '_')
        .flat_map(char::to_lowercase)
        .collect()
}

/// The service names a generated server base type can stand for, most specific first. Port of
/// Auryn's `_service_candidates` (`packages/grpc/.../stitch.py` L144-159): `Greeter::Service`
/// (Ruby, C++) names its parent, Go's `UnimplementedGreeterServer` and the suffixed bases
/// (`GreeterServicer`, `GreeterImplBase`, `GreeterBase`, `GreeterServer`, `GreeterService`) name
/// the service they wrap; a plain trait or class named like the service (tonic) is itself.
pub fn service_candidates(base: &str) -> Vec<String> {
    let parts: Vec<&str> = base.split([':', '.']).filter(|p| !p.is_empty()).collect();
    let Some(simple) = parts.last().copied() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if simple == "Service" && parts.len() >= 2 {
        out.push(parts[parts.len() - 2].to_string());
        return out;
    }
    if let Some(rest) = simple
        .strip_prefix("Unimplemented")
        .and_then(|r| r.strip_suffix("Server"))
        && !rest.is_empty()
    {
        out.push(rest.to_string());
    }
    for suffix in ["Servicer", "ImplBase", "Base", "Server", "Service"] {
        if let Some(rest) = simple.strip_suffix(suffix)
            && !rest.is_empty()
        {
            out.push(rest.to_string());
        }
    }
    out.push(simple.to_string());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fact_round_trips_and_rejects_plain_names() {
        let dst = encode_fact(FAMILY_GRPC_CLIENT, &["Greeter", "SayHello"]);
        assert_eq!(
            decode_fact(&dst),
            Some((FAMILY_GRPC_CLIENT, vec!["Greeter", "SayHello"]))
        );
        assert_eq!(decode_fact("helper"), None);
        assert_eq!(decode_fact("GET /users@L3"), None);
    }

    #[test]
    fn rpc_method_spellings_share_one_key() {
        assert_eq!(normalize_rpc_method("SayHello"), "sayhello");
        assert_eq!(normalize_rpc_method("say_hello"), "sayhello");
        assert_eq!(normalize_rpc_method("sayHello"), "sayhello");
        assert_ne!(normalize_rpc_method("say_hell"), "sayhello");
    }

    #[test]
    fn service_candidates_follow_the_generated_base_conventions() {
        assert_eq!(service_candidates("Greeter::Service"), ["Greeter"]);
        assert_eq!(
            service_candidates("greeter_pb2_grpc.GreeterServicer"),
            ["Greeter", "GreeterServicer"]
        );
        assert_eq!(
            service_candidates("pb.UnimplementedGreeterServer")[0],
            "Greeter"
        );
        assert_eq!(service_candidates("Greeter"), ["Greeter"]);
        assert_eq!(service_candidates("Servicer"), ["Servicer"]);
        assert!(service_candidates("").is_empty());
    }
}
