//! Bounds-restricted GLSL ES for theme materials.
//!
//! GLSL ES 3.00 leaves an out-of-range array, vector or matrix index and an
//! out-of-range `texelFetch` undefined. naga's GLSL backend writes dynamic
//! indexing unchecked whatever [`naga::proc::BoundsCheckPolicies`] asks, and
//! its texel-fetch checks need `textureQueryLevels`, which GLSL ES 3.00 lacks.
//! So [`restrict_module_for_gles`] rewrites a copy of a material's module
//! before the GLSL backend sees it: every dynamic index is clamped into its
//! array, vector or matrix, and every `textureLoad` reads level 0 at a
//! coordinate clamped into the texture. Whatever a material computes, each
//! load and store then lands inside what it names.
//!
//! The Vulkan tier compiles a material's WGSL through wgpu, which applies the
//! same restriction itself.

use anyhow::{bail, Context, Result};
use naga::{
    Arena, BinaryOperator, Block, Expression, Function, Handle, ImageClass, ImageDimension,
    ImageQuery, Literal, MathFunction, Range, SampleLevel, ScalarKind, Span, Statement, TypeInner,
    UniqueArena, VectorSize,
};

#[derive(Clone, Copy)]
enum Rewrite {
    Keep,
    /// A dynamic `Access` whose index is clamped to `0..=max`.
    ClampIndex {
        signed: bool,
        max: u32,
    },
    /// A `textureLoad` of a 2D texture whose coordinate is clamped into the
    /// texture's level-0 size.
    ClampTexel {
        signed: bool,
    },
}

/// A literal the rewrite needs, placed at the front of the arena.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum LiteralKey {
    I32(i32),
    U32(u32),
}

impl LiteralKey {
    fn literal(self) -> Literal {
        match self {
            Self::I32(value) => Literal::I32(value),
            Self::U32(value) => Literal::U32(value),
        }
    }

    fn of(signed: bool, value: u32) -> Self {
        if signed {
            Self::I32(i32::try_from(value).unwrap_or(i32::MAX))
        } else {
            Self::U32(value)
        }
    }
}

/// A copy of `module` whose every dynamic index and texel load is held in
/// range, with its validation. Refuses a module using anything the rewrite
/// does not know how to hold in range, so nothing passes unrestricted.
pub(crate) fn restrict_module_for_gles(
    module: &naga::Module,
    info: &naga::valid::ModuleInfo,
) -> Result<(naga::Module, naga::valid::ModuleInfo)> {
    let mut restricted = module.clone();
    for (handle, function) in restricted.functions.iter_mut() {
        restrict_function(function, &info[handle], &module.types)?;
    }
    for (index, entry_point) in restricted.entry_points.iter_mut().enumerate() {
        restrict_function(
            &mut entry_point.function,
            info.get_entry_point(index),
            &module.types,
        )?;
    }
    let restricted_info = naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::empty(),
    )
    .validate(&restricted)
    .context("the bounds-restricted shader does not pass validation")?;
    Ok((restricted, restricted_info))
}

fn indexed_length(inner: &TypeInner, types: &UniqueArena<naga::Type>) -> Option<u32> {
    match *inner {
        TypeInner::Array {
            size: naga::ArraySize::Constant(len),
            ..
        } => Some(len.get()),
        TypeInner::Vector { size, .. }
        | TypeInner::ValuePointer {
            size: Some(size), ..
        } => Some(size as u32),
        TypeInner::Matrix { columns, .. } => Some(columns as u32),
        TypeInner::Pointer { base, .. } => match types[base].inner {
            TypeInner::Pointer { .. } => None,
            ref pointee => indexed_length(pointee, types),
        },
        _ => None,
    }
}

fn integer_signedness(inner: &TypeInner) -> Option<bool> {
    match *inner {
        TypeInner::Scalar(naga::Scalar {
            kind: ScalarKind::Sint,
            width: 4,
        }) => Some(true),
        TypeInner::Scalar(naga::Scalar {
            kind: ScalarKind::Uint,
            width: 4,
        }) => Some(false),
        _ => None,
    }
}

fn plan_function(
    function: &Function,
    info: &naga::valid::FunctionInfo,
    types: &UniqueArena<naga::Type>,
) -> Result<Vec<Rewrite>> {
    let mut plan = Vec::with_capacity(function.expressions.len());
    for (_, expression) in function.expressions.iter() {
        let rewrite = match *expression {
            Expression::Access { base, index } => {
                let Some(len) = indexed_length(info[base].ty.inner_with(types), types) else {
                    bail!("a theme material indexes something whose length is not fixed");
                };
                let Some(signed) = integer_signedness(info[index].ty.inner_with(types)) else {
                    bail!("a theme material indexes with something other than i32 or u32");
                };
                Rewrite::ClampIndex {
                    signed,
                    max: len.saturating_sub(1),
                }
            }
            Expression::ImageLoad {
                image,
                coordinate,
                array_index,
                sample,
                level,
            } => {
                let TypeInner::Image {
                    dim: ImageDimension::D2,
                    arrayed: false,
                    class: ImageClass::Sampled { multi: false, .. },
                } = *info[image].ty.inner_with(types)
                else {
                    bail!("a theme material may load texels only from a plain 2D texture");
                };
                if array_index.is_some() || sample.is_some() {
                    bail!("a theme material may load texels only from a plain 2D texture");
                }
                let level_zero = level.is_some_and(|level| {
                    matches!(
                        function.expressions[level],
                        Expression::Literal(Literal::I32(0) | Literal::U32(0))
                    )
                });
                if !level_zero {
                    bail!("a theme material may load texels only from level 0 of a texture");
                }
                let signed = match *info[coordinate].ty.inner_with(types) {
                    TypeInner::Vector {
                        size: VectorSize::Bi,
                        scalar,
                    } => match integer_signedness(&TypeInner::Scalar(scalar)) {
                        Some(signed) => signed,
                        None => bail!("a theme material loads a texel at a non-integer coordinate"),
                    },
                    _ => bail!("a theme material loads a texel at a non-2D coordinate"),
                };
                Rewrite::ClampTexel { signed }
            }
            _ => Rewrite::Keep,
        };
        plan.push(rewrite);
    }
    Ok(plan)
}

fn restrict_function(
    function: &mut Function,
    info: &naga::valid::FunctionInfo,
    types: &UniqueArena<naga::Type>,
) -> Result<()> {
    let plan = plan_function(function, info, types)?;
    if plan.iter().all(|rewrite| matches!(rewrite, Rewrite::Keep)) {
        return Ok(());
    }

    let mut literal_keys = Vec::new();
    for rewrite in &plan {
        match *rewrite {
            Rewrite::Keep => {}
            Rewrite::ClampIndex { signed, max } => {
                if signed {
                    literal_keys.push(LiteralKey::I32(0));
                }
                literal_keys.push(LiteralKey::of(signed, max));
            }
            Rewrite::ClampTexel { signed } => {
                literal_keys.push(LiteralKey::of(signed, 1));
                if signed {
                    literal_keys.push(LiteralKey::I32(0));
                }
            }
        }
    }

    let old = std::mem::take(&mut function.expressions);
    let mut new = Arena::new();
    // Literals need no emitting, so they go first: every expression the
    // rewrite inserts can name them, and no emitted range is split.
    let mut literals = std::collections::HashMap::new();
    for key in literal_keys {
        literals
            .entry(key)
            .or_insert_with(|| new.append(Expression::Literal(key.literal()), Span::UNDEFINED));
    }
    let literal = |key: LiteralKey| literals[&key];

    // `first[i]` is the first new expression old expression `i` produced,
    // `last[i]` the one standing for it.
    let mut first: Vec<Handle<Expression>> = Vec::with_capacity(old.len());
    let mut last: Vec<Handle<Expression>> = Vec::with_capacity(old.len());
    for ((handle, expression), rewrite) in old.iter().zip(&plan) {
        let span = old.get_span(handle);
        let map = |h: Handle<Expression>| last[h.index()];
        let (start, stand_in) = match *rewrite {
            Rewrite::Keep => {
                let h = new.append(remap_expression(expression, &map)?, span);
                (h, h)
            }
            Rewrite::ClampIndex { signed, max } => {
                let Expression::Access { base, index } = *expression else {
                    unreachable!("planned from an Access");
                };
                let clamped = if signed {
                    Expression::Math {
                        fun: MathFunction::Clamp,
                        arg: map(index),
                        arg1: Some(literal(LiteralKey::I32(0))),
                        arg2: Some(literal(LiteralKey::of(true, max))),
                        arg3: None,
                    }
                } else {
                    Expression::Math {
                        fun: MathFunction::Min,
                        arg: map(index),
                        arg1: Some(literal(LiteralKey::U32(max))),
                        arg2: None,
                        arg3: None,
                    }
                };
                let index = new.append(clamped, span);
                let access = new.append(
                    Expression::Access {
                        base: map(base),
                        index,
                    },
                    span,
                );
                (index, access)
            }
            Rewrite::ClampTexel { signed } => {
                let Expression::ImageLoad {
                    image,
                    coordinate,
                    level: Some(level),
                    ..
                } = *expression
                else {
                    unreachable!("planned from an ImageLoad with a level");
                };
                let (image, coordinate, level) = (map(image), map(coordinate), map(level));
                let size = new.append(
                    Expression::ImageQuery {
                        image,
                        query: ImageQuery::Size { level: Some(level) },
                    },
                    span,
                );
                let size = if signed {
                    new.append(
                        Expression::As {
                            expr: size,
                            kind: ScalarKind::Sint,
                            convert: Some(4),
                        },
                        span,
                    )
                } else {
                    size
                };
                let one = new.append(
                    Expression::Splat {
                        size: VectorSize::Bi,
                        value: literal(LiteralKey::of(signed, 1)),
                    },
                    span,
                );
                let highest = new.append(
                    Expression::Binary {
                        op: BinaryOperator::Subtract,
                        left: size,
                        right: one,
                    },
                    span,
                );
                let mut clamped = new.append(
                    Expression::Math {
                        fun: MathFunction::Min,
                        arg: coordinate,
                        arg1: Some(highest),
                        arg2: None,
                        arg3: None,
                    },
                    span,
                );
                if signed {
                    let zero = new.append(
                        Expression::Splat {
                            size: VectorSize::Bi,
                            value: literal(LiteralKey::I32(0)),
                        },
                        span,
                    );
                    clamped = new.append(
                        Expression::Math {
                            fun: MathFunction::Max,
                            arg: clamped,
                            arg1: Some(zero),
                            arg2: None,
                            arg3: None,
                        },
                        span,
                    );
                }
                let load = new.append(
                    Expression::ImageLoad {
                        image,
                        coordinate: clamped,
                        array_index: None,
                        sample: None,
                        level: Some(level),
                    },
                    span,
                );
                (size, load)
            }
        };
        first.push(start);
        last.push(stand_in);
    }
    function.expressions = new;

    let map = |h: Handle<Expression>| last[h.index()];
    for (_, local) in function.local_variables.iter_mut() {
        local.init = local.init.map(map);
    }
    let named = std::mem::take(&mut function.named_expressions);
    for (handle, name) in named {
        function.named_expressions.insert(map(handle), name);
    }
    let body = std::mem::take(&mut function.body);
    function.body = remap_block(body, &first, &last)?;
    Ok(())
}

fn remap_expression(
    expression: &Expression,
    map: &dyn Fn(Handle<Expression>) -> Handle<Expression>,
) -> Result<Expression> {
    let opt = |h: Option<Handle<Expression>>| h.map(map);
    Ok(match *expression {
        Expression::Literal(_)
        | Expression::Constant(_)
        | Expression::Override(_)
        | Expression::ZeroValue(_)
        | Expression::FunctionArgument(_)
        | Expression::GlobalVariable(_)
        | Expression::LocalVariable(_)
        | Expression::CallResult(_) => expression.clone(),
        Expression::Compose { ty, ref components } => Expression::Compose {
            ty,
            components: components.iter().copied().map(map).collect(),
        },
        Expression::Access { base, index } => Expression::Access {
            base: map(base),
            index: map(index),
        },
        Expression::AccessIndex { base, index } => Expression::AccessIndex {
            base: map(base),
            index,
        },
        Expression::Splat { size, value } => Expression::Splat {
            size,
            value: map(value),
        },
        Expression::Swizzle {
            size,
            vector,
            pattern,
        } => Expression::Swizzle {
            size,
            vector: map(vector),
            pattern,
        },
        Expression::Load { pointer } => Expression::Load {
            pointer: map(pointer),
        },
        Expression::ImageSample {
            image,
            sampler,
            gather,
            coordinate,
            array_index,
            offset,
            level,
            depth_ref,
            clamp_to_edge,
        } => Expression::ImageSample {
            image: map(image),
            sampler: map(sampler),
            gather,
            coordinate: map(coordinate),
            array_index: opt(array_index),
            offset: opt(offset),
            level: match level {
                SampleLevel::Auto => SampleLevel::Auto,
                SampleLevel::Zero => SampleLevel::Zero,
                SampleLevel::Exact(h) => SampleLevel::Exact(map(h)),
                SampleLevel::Bias(h) => SampleLevel::Bias(map(h)),
                SampleLevel::Gradient { x, y } => SampleLevel::Gradient {
                    x: map(x),
                    y: map(y),
                },
            },
            depth_ref: opt(depth_ref),
            clamp_to_edge,
        },
        Expression::ImageQuery { image, query } => Expression::ImageQuery {
            image: map(image),
            query: match query {
                ImageQuery::Size { level } => ImageQuery::Size { level: opt(level) },
                other => other,
            },
        },
        Expression::Unary { op, expr } => Expression::Unary {
            op,
            expr: map(expr),
        },
        Expression::Binary { op, left, right } => Expression::Binary {
            op,
            left: map(left),
            right: map(right),
        },
        Expression::Select {
            condition,
            accept,
            reject,
        } => Expression::Select {
            condition: map(condition),
            accept: map(accept),
            reject: map(reject),
        },
        Expression::Derivative { axis, ctrl, expr } => Expression::Derivative {
            axis,
            ctrl,
            expr: map(expr),
        },
        Expression::Relational { fun, argument } => Expression::Relational {
            fun,
            argument: map(argument),
        },
        Expression::Math {
            fun,
            arg,
            arg1,
            arg2,
            arg3,
        } => Expression::Math {
            fun,
            arg: map(arg),
            arg1: opt(arg1),
            arg2: opt(arg2),
            arg3: opt(arg3),
        },
        Expression::As {
            expr,
            kind,
            convert,
        } => Expression::As {
            expr: map(expr),
            kind,
            convert,
        },
        // Texel loads are rewritten, never copied; the rest a theme
        // material's policy refuses before it gets here.
        _ => bail!("a theme material uses an expression its GLSL cannot hold in range"),
    })
}

fn remap_block(
    block: Block,
    first: &[Handle<Expression>],
    last: &[Handle<Expression>],
) -> Result<Block> {
    let map = |h: Handle<Expression>| last[h.index()];
    let mut out = Block::new();
    for (statement, span) in block.span_into_iter() {
        let statement = match statement {
            Statement::Emit(range) => {
                let Some((from, to)) = range.first_and_last() else {
                    continue;
                };
                Statement::Emit(Range::new_from_bounds(
                    first[from.index()],
                    last[to.index()],
                ))
            }
            Statement::Block(inner) => Statement::Block(remap_block(inner, first, last)?),
            Statement::If {
                condition,
                accept,
                reject,
            } => Statement::If {
                condition: map(condition),
                accept: remap_block(accept, first, last)?,
                reject: remap_block(reject, first, last)?,
            },
            Statement::Switch { selector, cases } => Statement::Switch {
                selector: map(selector),
                cases: cases
                    .into_iter()
                    .map(|case| {
                        Ok(naga::SwitchCase {
                            body: remap_block(case.body, first, last)?,
                            ..case
                        })
                    })
                    .collect::<Result<_>>()?,
            },
            Statement::Loop {
                body,
                continuing,
                break_if,
            } => Statement::Loop {
                body: remap_block(body, first, last)?,
                continuing: remap_block(continuing, first, last)?,
                break_if: break_if.map(map),
            },
            Statement::Return { value } => Statement::Return {
                value: value.map(map),
            },
            Statement::Store { pointer, value } => Statement::Store {
                pointer: map(pointer),
                value: map(value),
            },
            Statement::Call {
                function,
                arguments,
                result,
            } => Statement::Call {
                function,
                arguments: arguments.into_iter().map(map).collect(),
                result: result.map(map),
            },
            statement @ (Statement::Break
            | Statement::Continue
            | Statement::Kill
            | Statement::ControlBarrier(_)
            | Statement::MemoryBarrier(_)) => statement,
            _ => bail!("a theme material uses a statement its GLSL cannot hold in range"),
        };
        out.push(statement, span);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pass3d::MATERIAL_PASS_PRELUDE_WGSL;
    use crate::wgsl::{validate_and_compile_with_policy, ShaderPolicy};

    /// A material indexing a local array, a uniform array and a texture at
    /// positions only the frame decides.
    const DYNAMIC_FRAGMENT: &str = "
        @fragment
        fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
            let i = i32(v.position.x);
            var weights = array<f32, 4>(0.1, 0.2, 0.3, 0.4);
            weights[i] = 1.0;
            let row = mp.params[u32(v.position.y)];
            let texel = textureLoad(input0, vec2<i32>(i, -i), 0);
            return row * weights[i] + texel;
        }
    ";

    fn material(fragment: &str) -> String {
        format!("{MATERIAL_PASS_PRELUDE_WGSL}{fragment}")
    }

    fn parsed(source: &str) -> (naga::Module, naga::valid::ModuleInfo) {
        let module = naga::front::wgsl::parse_str(source).unwrap();
        let info = naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::empty(),
        )
        .validate(&module)
        .unwrap();
        (module, info)
    }

    fn literal_u32(function: &Function, h: Handle<Expression>) -> Option<u32> {
        match function.expressions[h] {
            Expression::Literal(Literal::U32(v)) => Some(v),
            Expression::Literal(Literal::I32(v)) => u32::try_from(v).ok(),
            _ => None,
        }
    }

    /// Every dynamic index in `function` is clamped to at most `len - 1` of
    /// what it indexes, and every texel load reads a clamped coordinate.
    fn assert_held_in_range(
        function: &Function,
        info: &naga::valid::FunctionInfo,
        types: &UniqueArena<naga::Type>,
    ) -> (usize, usize) {
        let (mut indices, mut loads) = (0, 0);
        for (_, expression) in function.expressions.iter() {
            match *expression {
                Expression::Access { base, index } => {
                    let len = indexed_length(info[base].ty.inner_with(types), types).unwrap();
                    let highest = match function.expressions[index] {
                        Expression::Math {
                            fun: MathFunction::Clamp,
                            arg1: Some(low),
                            arg2: Some(high),
                            ..
                        } => {
                            assert_eq!(literal_u32(function, low), Some(0));
                            literal_u32(function, high)
                        }
                        Expression::Math {
                            fun: MathFunction::Min,
                            arg1: Some(high),
                            arg2: None,
                            ..
                        } => literal_u32(function, high),
                        ref other => panic!("an unclamped index {other:?}"),
                    };
                    assert_eq!(highest, Some(len - 1));
                    indices += 1;
                }
                Expression::ImageLoad { coordinate, .. } => {
                    assert!(
                        matches!(
                            function.expressions[coordinate],
                            Expression::Math {
                                fun: MathFunction::Max | MathFunction::Min,
                                ..
                            }
                        ),
                        "an unclamped texel coordinate"
                    );
                    loads += 1;
                }
                _ => {}
            }
        }
        (indices, loads)
    }

    #[test]
    fn every_dynamic_index_and_texel_load_of_a_material_is_held_in_range() {
        let (module, info) = parsed(&material(DYNAMIC_FRAGMENT));
        let (restricted, restricted_info) = restrict_module_for_gles(&module, &info).unwrap();
        let (mut indices, mut loads) = (0, 0);
        for (handle, function) in restricted.functions.iter() {
            let (i, l) =
                assert_held_in_range(function, &restricted_info[handle], &restricted.types);
            indices += i;
            loads += l;
        }
        for (index, entry_point) in restricted.entry_points.iter().enumerate() {
            let (i, l) = assert_held_in_range(
                &entry_point.function,
                restricted_info.get_entry_point(index),
                &restricted.types,
            );
            indices += i;
            loads += l;
        }
        // The prelude's corner table, the store and load of `weights`, the
        // uniform row; the prelude's two loaders and the material's load.
        assert_eq!((indices, loads), (4, 3));
    }

    #[test]
    fn theme_material_glsl_clamps_what_trusted_glsl_leaves_unchecked() {
        let source = material(DYNAMIC_FRAGMENT);
        let theme =
            validate_and_compile_with_policy(&source, &ShaderPolicy::theme_material()).unwrap();
        let trusted = validate_and_compile_with_policy(&source, &ShaderPolicy::built_in()).unwrap();
        let fragment = |compiled: &crate::wgsl::CompiledShader| {
            compiled
                .glsl_es
                .iter()
                .find(|ep| ep.name == "fs_main")
                .unwrap()
                .source
                .clone()
        };
        let (theme, trusted) = (fragment(&theme), fragment(&trusted));
        assert!(theme.starts_with("#version 300 es"), "{theme}");
        assert_eq!(trusted.matches("textureSize(").count(), 0, "{trusted}");
        assert!(
            theme.matches("textureSize(").count() >= theme.matches("texelFetch(").count(),
            "{theme}"
        );
        for (held, unchecked) in [
            ("weights[min(max(i, 0), 3)] = 1.0;", "weights[i] = 1.0;"),
            (
                "params[min(uint(v.position.y), 3u)]",
                "params[uint(v.position.y)]",
            ),
        ] {
            assert!(theme.contains(held), "{theme}");
            assert!(trusted.contains(unchecked), "{trusted}");
        }
    }

    #[test]
    fn a_material_loading_any_level_but_zero_is_refused() {
        let source = material(
            "
            @fragment
            fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
                return textureLoad(input0, vec2<i32>(0, 0), i32(v.position.x));
            }
        ",
        );
        let error =
            validate_and_compile_with_policy(&source, &ShaderPolicy::theme_material()).unwrap_err();
        assert!(format!("{error:#}").contains("level 0"), "{error:#}");
    }

    #[test]
    fn every_shipped_material_holds_in_range_on_gles() {
        use crate::theme_bundle::{
            shipped_bundle_source, BundleAssetSource, MAX_MATERIAL_WGSL_BYTES,
        };
        use seeddesk_appearance::appearance::theme::{Theme, SHIPPED};
        let mut checked = 0usize;
        for shipped in SHIPPED {
            let theme = Theme::parse(shipped.file).expect("shipped theme parses");
            let Some(bundle) = theme.bundle else {
                continue;
            };
            let source = shipped_bundle_source(shipped.name).expect("bundled theme carries files");
            for material in &bundle.materials {
                let bytes = source
                    .read_asset(&material.wgsl_path, MAX_MATERIAL_WGSL_BYTES)
                    .unwrap_or_else(|e| panic!("{}: {e:#}", material.id));
                let wgsl = String::from_utf8(bytes).expect("material WGSL is UTF-8");
                let policy = crate::theme_bundle::preparation::MaterialBudget::of(material.role);
                let compiled = validate_and_compile_with_policy(&wgsl, &policy.policy())
                    .unwrap_or_else(|e| panic!("{}: {e:#}", material.id));
                assert_eq!(compiled.glsl_es.len(), 2, "{}", material.id);
                checked += 1;
            }
        }
        assert!(checked > 0, "at least one shipped bundle material checked");
    }
}
