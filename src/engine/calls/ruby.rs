//! Ruby の裸の識別子は、その位置までに束縛されたローカル変数と区別する。
use std::collections::HashSet;
use tree_sitter::Node;

#[derive(Default)]
pub(super) struct Locals<'a> {
    methods: Vec<(usize, HashSet<&'a str>)>,
    blocks: Vec<(usize, Vec<&'a str>)>,
}

impl<'a> Locals<'a> {
    pub(super) fn bare_call(
        &mut self,
        node: Node<'_>,
        path: &[Node<'_>],
        source: &'a [u8],
    ) -> bool {
        let depth = path.len();
        while self.blocks.last().is_some_and(|(d, _)| *d >= depth) {
            let (d, names) = self.blocks.pop().unwrap();
            while self.methods.last().is_some_and(|(m, _)| *m >= d) {
                self.methods.pop();
            }
            if let Some((_, locals)) = self.methods.last_mut() {
                for name in names {
                    locals.remove(name);
                }
            }
        }
        while self.methods.last().is_some_and(|(d, _)| *d >= depth) {
            self.methods.pop();
        }
        match node.kind() {
            "program" | "method" | "singleton_method" | "class" | "module" => {
                self.methods.push((depth, HashSet::new()));
                return false;
            }
            "block" | "do_block" | "lambda" => {
                self.blocks.push((depth, Vec::new()));
                return false;
            }
            "identifier" => {}
            _ => return false,
        }
        let (Some(parent), Some((start, locals)), Ok(name)) =
            (path.last(), self.methods.last_mut(), node.utf8_text(source))
        else {
            return false;
        };
        let field = |key| parent.child_by_field_name(key) == Some(node);
        let binding = match parent.kind() {
            "method_parameters"
            | "block_parameters"
            | "lambda_parameters"
            | "left_assignment_list"
            | "destructured_parameter"
            | "rest_assignment" => true,
            "optional_parameter"
            | "keyword_parameter"
            | "splat_parameter"
            | "hash_splat_parameter"
            | "block_parameter" => field("name"),
            "assignment" | "operator_assignment" => field("left"),
            "for" => field("pattern"),
            "exception_variable" => true,
            "call" if field("method") => return false,
            "method" | "singleton_method" | "alias" | "undef" | "simple_symbol" => return false,
            _ => false,
        };
        if binding {
            if locals.insert(name)
                && let Some((d, names)) = self.blocks.last_mut()
                && *d > *start
            {
                names.push(name);
            }
            return false;
        }
        let numbered = self.blocks.last().is_some_and(|(d, _)| d > start)
            && matches!(name.as_bytes(), [b'_', b'1'..=b'9']);
        !numbered && !locals.contains(name)
    }
}
