//! The first step of lowering a statement: its inputs are joined, and the lists that are read at the same
//! variable are made to line up. It is the only step that depends on how the entries are stored.
//!
//! A list has every place, only some of them, or runs. Where one that has every place meets one that does not,
//! the loop goes over the places or runs that are stored, and the list that has every place is read where they
//! say. Where runs meet runs, it goes over the stretches that they have in common. Finding those places is
//! apart from taking the values there, which [`Aligned::scope`] writes.
//!
//! Not built yet: joins by a key; two inputs whose lists have only some places, and one of those next to runs;
//! lists that have only some places on the rows that are joined to others, or where rows of the strip were filtered.

use datafusion::common::JoinType;
use datafusion::functions_nested::expr_fn::array_repeat;
use datafusion::logical_expr::{Expr as DfExpr, LogicalPlan, LogicalPlanBuilder};
use hail_core::expr::FieldRef;
use hail_core::frames::{FieldType, Lookup, ScheduledField, ScheduledInput, ScheduledSubscript};
use hail_core::functions::lists::{
    element, places_of, searchsorted, shared, take_place, take_places, unshared, zip_map,
};
use hail_core::functions::runs::{intersect, part};
use hail_core::functions::{if_else, literal};
use hail_core::layout::{COORDINATE, Coord, Level, Stored, index_values};
use hail_core::types::{HailType, Name};

use super::compute::{Read, Scope};
use super::{
    LENGTH, Lines, LowerError, NOT_NUMBERED, PLACES, RUNS, check_every_row, is_numbers, scalar,
    stored,
};
use crate::df_ext::{column, int, length, project};

/// The column of an input that lists the coordinates of the places of a variable.
pub fn numbers_in(input: &ScheduledInput, var: &Name) -> Option<Name> {
    let layout = input.frame.layout();
    let mut listed = layout.listed().into_iter();
    let (role, _) = listed.find(|(role, level)| {
        matches!(level, Level::Numbered(_)) && input.var(role) == Some(var)
    })?;
    Some(role.clone())
}

/// The rows that a statement loops over, and how the lists on them line up.
pub struct Aligned<'l, 'a> {
    of: Lines<'l, 'a>,
    pub plan: LogicalPlan,
    /// The rows are those of this input, each next to the row of every other input that it is read with.
    pub relation: Option<&'l ScheduledInput>,
    /// The inputs whose columns were joined to it.
    joined: Vec<&'l ScheduledInput>,
    /// The variables that are columns: the role that each is in the relation, and the variable.
    pub from: Vec<(&'l Name, &'l Name)>,
    /// The variable that does not range over every place, if there is one.
    sparse: Option<Sparse<'l>>,
}

/// What a variable goes over that does not range over every place.
pub struct Sparse<'l> {
    pub var: &'l Name,
    /// The places that the loop goes over, or the ends of the runs, with the type of each.
    pub coordinates: Vec<(DfExpr, HailType)>,
    /// Where a list of every place has the value for each of these. Nothing lists the points of runs.
    pub places: Option<DfExpr>,
    /// The small frame whose runs meet those of the rows, if there is one. The loop then goes over
    /// [`RUNS`], which are what they have in common.
    met: Option<&'l Name>,
}

/// The column that has [`Sparse::places`], if they had to be looked for.
const FOUND: &str = " found";
/// The block of a list of every place that calls or runs are looked for in.
const LISTED: &str = " listed";

const TWO: &str = "reading two sets of lists that have only some places";

/// The places of a list that each call or run on a row covers.
pub struct Covered {
    pub plan: LogicalPlan,
    /// The first place of each, and the one after its last.
    pub ends: [DfExpr; 2],
    /// How many calls or runs the row has.
    pub count: DfExpr,
}

impl<'l, 'a> Aligned<'l, 'a> {
    /// `⋈` and `⟕`: the rows of one input, with those of the others that are read at the same coordinates.
    /// The rows are those of the frame that the statement extends, unless it adds what is reduced from more.
    pub fn new(of: Lines<'l, 'a>) -> Result<Aligned<'l, 'a>, LowerError> {
        let inputs = of.statement.inputs.iter();
        let inputs = inputs.filter(|input| !input.frame.is_value() && input.lookup().is_none());
        let mut relations = Vec::new();
        for input in inputs {
            if is_numbers(input) {
                return Err(of.not_built("the numbers of blocks as rows"));
            }
            if input.frame.left_by().is_some() {
                return Err(of.not_built("reading rows that can be missing"));
            }
            let top = input.frame.top().iter().map(|top| {
                let var = input.var(&top.role);
                Ok((&top.role, var.ok_or_else(|| of.not_built("a join"))?))
            });
            let top = top.collect::<Result<Vec<(&Name, &Name)>, LowerError>>()?;
            if (1..top.len()).any(|i| top[..i].iter().any(|(_, var)| *var == top[i].1)) {
                return Err(of.not_built("reading a frame along its diagonal"));
            }
            relations.push((input, top));
        }
        let covers = |rows: &[(&Name, &Name)], other: &[(&Name, &Name)]| {
            let mut vars = other.iter();
            vars.all(|(_, var)| rows.iter().any(|(_, column)| column == var))
        };
        let is_base = |input: &ScheduledInput| of.statement.extends.as_ref() == Some(&input.name);
        let has_all = |(input, top): &&(&ScheduledInput, Vec<(&Name, &Name)>)| {
            !of.frame.is_optional(&input.name)
                && relations.iter().all(|(_, other)| covers(top, other))
        };
        let base = relations.iter().filter(|(input, _)| is_base(input));
        let relation = base.chain(&relations).find(has_all);
        let Some((relation, from)) = relation else {
            return match relations.is_empty() {
                true => {
                    let mut rows = Aligned {
                        of,
                        plan: LogicalPlanBuilder::empty(true).build()?,
                        relation: None,
                        joined: vec![],
                        from: vec![],
                        sparse: None,
                    };
                    rows.look_up()?;
                    Ok(rows)
                }
                false
                    if relations
                        .iter()
                        .any(|(input, _)| of.frame.is_optional(&input.name)) =>
                {
                    Err(of.not_built("reading what is not stored, where nothing lists it"))
                }
                false => Err(of.not_built("a join")),
            };
        };
        let mut rows = Aligned {
            of,
            plan: of.lowering.relations[&relation.frame].clone(),
            relation: Some(*relation),
            joined: vec![],
            from: from.clone(),
            sparse: None,
        };
        for (input, top) in &relations {
            // The same rows can be read twice, with their lists at different places.
            if input.frame == relation.frame && top == from {
                continue;
            }
            let fields = input.frame.fields().iter();
            let fields = fields.filter(|field| field.stored == Stored::Column);
            let fields = fields.map(|field| {
                let list = column(&field.name);
                // A row is read by many, so its lists are not copied to each.
                let list = match (&field.nested[..], &field.ty) {
                    ([], _) => list,
                    ([_], FieldType::Value(ty)) => shared(list, &ty.arrow()),
                    ([_], FieldType::Index(ty)) => shared(list, &index_values(&ty.into).arrow()),
                    _ => return Err(of.not_built("a join with tiles")),
                };
                Ok((of.found(input, &field.name), list))
            });
            let mut columns = fields.collect::<Result<Vec<_>, LowerError>>()?;
            // DataFusion has to copy a shared list to say how long it is, so that is a column.
            let mut lists = input
                .frame
                .fields()
                .iter()
                .filter(|field| !field.nested.is_empty());
            for (role, ty) in input.frame.layout().places() {
                let list = shared(column(&role), &ty.arrow());
                columns.push((of.found(input, &role), list));
            }
            if let Some(list) = lists.next() {
                if lists.any(|other| other.nested != list.nested) {
                    return Err(of.not_built("a join with lists over two variables"));
                }
                // The numbers of the places are read anyway, and the list may not be.
                let mut numbers = list.nested.iter();
                let numbers = numbers.find(|(role, _)| input.frame.numbered(role).is_some());
                let list = numbers.map_or(&list.name, |(role, _)| role);
                columns.push((of.found(input, &LENGTH.into()), length(column(list))));
            }
            let (mut one, mut other) = (vec![], vec![]);
            for (at, (role, var)) in input.frame.top().iter().zip(top) {
                let (own, _) = from
                    .iter()
                    .find(|(_, column)| column == var)
                    .expect("it has all");
                if matches!(at.coord, Coord::Key(_) | Coord::Run) {
                    return Err(of.not_built("a join by a key"));
                }
                one.push(column(own));
                other.push(column(&of.found(input, role)));
                columns.push((of.found(input, role), column(role)));
            }
            let table = project(of.lowering.relations[&input.frame].clone(), columns)?;
            let kind = match of.frame.is_optional(&input.name) {
                true => JoinType::Left,
                false => JoinType::Inner,
            };
            rows.plan = LogicalPlanBuilder::from(rows.plan)
                .join_with_expr_keys(table, kind, (one, other), None)?
                .build()?;
            rows.joined.push(*input);
        }
        rows.along_sparse()?;
        rows.look_up()?;
        Ok(rows)
    }

    /// Which variable goes over lists that do not have every place, and where those are in the lists that do.
    fn along_sparse(&mut self) -> Result<(), LowerError> {
        type Found<'l> = (&'l ScheduledInput, &'l Name, Coord, &'l ScheduledSubscript);
        let of = self.of;
        let (mut on_rows, mut small): (Option<Found>, Option<Found>) = (None, None);
        for input in &of.statement.inputs {
            let layout = input.frame.layout();
            let is_small = input.frame.is_value();
            if input.lookup().is_some() || (is_small && layout.sparse().is_empty()) {
                check_every_row(&input.frame)?;
                continue;
            }
            for (role, coord) in layout.sparse() {
                let Some((role, at)) = input.at.get_key_value(role) else {
                    if is_small {
                        check_every_row(&input.frame)?;
                    }
                    continue;
                };
                let found = if is_small { &mut small } else { &mut on_rows };
                let is_other = |(_, _, _, other): &Found| *other != at || is_small;
                if self.is_joined(input) || found.as_ref().is_some_and(is_other) {
                    return Err(of.not_built(TWO));
                }
                *found = Some((input, role, coord.clone(), at));
            }
        }
        let Some((_, role, coord, at)) = on_rows else {
            return match small {
                Some((input, ..)) => check_every_row(&input.frame),
                None => Ok(()),
            };
        };
        let var = match at {
            ScheduledSubscript::Var(var) => var,
            ScheduledSubscript::Through(_) => {
                let form = "reading lists that have only some places through an index field";
                return Err(of.not_built(form));
            }
            ScheduledSubscript::Lookup(_) => return Err(of.not_built("a join")),
        };
        if self.role(var).is_some() {
            return Err(of.not_built("one place of lists that have only some"));
        }
        let columns = coord.columns(role);
        if let Some((runs, other_role, other, other_at)) = small {
            if (&coord, &other) != (&Coord::Run, &Coord::Run) || at != other_at {
                return Err(of.not_built(TWO));
            }
            let ends = |of: &[(Name, HailType)]| [of[0].0.clone(), of[1].0.clone()];
            let small = &of.lowering.relations[&runs.frame];
            let [lo, hi] = ends(&other.columns(other_role)).map(|end| {
                let list = project(small.clone(), vec![(end.clone(), column(&end))])?;
                Ok::<_, LowerError>(scalar(list))
            });
            let met = intersect(ends(&columns).map(|end| column(&end)), [lo?, hi?]);
            self.add(RUNS, met)?;
            let ends = columns.into_iter().zip(["lo", "hi"]);
            let ends = ends.map(|((_, ty), end)| (part(column(RUNS), end), ty));
            self.sparse = Some(Sparse {
                var,
                coordinates: ends.collect(),
                places: None,
                met: Some(&runs.name),
            });
            return Ok(());
        }
        // Only the places that are in these lists matter, so they are looked for in the numbers of the others, and
        // not the other way.
        let places = match self.numbered(var) {
            None => (coord == Coord::Flat).then(|| column(role)),
            Some((numbers, _)) => {
                self.add(FOUND, places_of(numbers, column(role)))?;
                Some(column(FOUND))
            }
        };
        let columns = columns.into_iter();
        self.sparse = Some(Sparse {
            var,
            coordinates: columns.map(|(name, ty)| (column(&name), ty)).collect(),
            places,
            met: None,
        });
        Ok(())
    }

    /// One more column on the rows.
    fn add(&mut self, name: &str, value: DfExpr) -> Result<(), LowerError> {
        let names = self.plan.schema().fields().iter();
        let names = names.map(|field| Name::from(field.name().as_str()));
        let mut columns: Vec<_> = names.map(|name| (name.clone(), column(&name))).collect();
        columns.push((name.into(), value));
        self.plan = project(self.plan.clone(), columns)?;
        Ok(())
    }

    fn is_joined(&self, input: &ScheduledInput) -> bool {
        self.joined.iter().any(|joined| joined.name == input.name)
    }

    /// The role of a variable that is a column, in the relation.
    pub fn role(&self, var: &Name) -> Option<&'l Name> {
        let (role, _) = self.from.iter().find(|(_, column)| *column == var)?;
        Some(role)
    }

    /// Whether a variable ranges over only some places, or over runs.
    pub fn is_sparse(&self, var: &Name) -> bool {
        self.sparse.as_ref().is_some_and(|sparse| sparse.var == var)
    }

    /// What such a variable goes over, if there is one.
    pub fn sparse(&self) -> Option<&Sparse<'l>> {
        self.sparse.as_ref()
    }

    /// The small frame whose runs meet those of the rows.
    pub fn met(&self) -> Option<&'l Name> {
        self.sparse.as_ref()?.met
    }

    /// The column that lists the coordinates of the places of a variable, if an input has one next to its lists,
    /// and whether it is shared.
    fn numbered(&self, var: &Name) -> Option<(DfExpr, bool)> {
        self.of.statement.inputs.iter().find_map(|input| {
            let role = numbers_in(input, var)?;
            Some(match self.is_joined(input) {
                true => (column(&self.of.found(input, &role)), true),
                false => (column(&role), false),
            })
        })
    }

    /// The same as a list to keep or to open.
    pub fn numbers(&self, var: &Name) -> Option<DfExpr> {
        let (list, is_shared) = self.numbered(var)?;
        Some(if is_shared { unshared(list) } else { list })
    }

    /// `⟕`: the rows, with those of each input that a Lookup finds.
    fn look_up(&mut self) -> Result<(), LowerError> {
        let of = self.of;
        for input in &of.statement.inputs {
            let Some(Lookup { at, key }) = input.lookup() else {
                continue;
            };
            let asked = at.iter().map(|field| {
                let read = of.statement.field(field)?;
                match self.relation {
                    Some(rows) if rows.name == field.input && read.nested.is_empty() => {
                        Ok(stored(&rows.frame, read))
                    }
                    _ => Err(of.not_built("a lookup in a relation by what is not on the rows")),
                }
            });
            let asked = asked.collect::<Result<Vec<_>, LowerError>>()?;
            let fields = input.frame.fields().iter();
            let fields = fields.filter(|field| field.nested.is_empty());
            let fields =
                fields.map(|field| (of.found(input, &field.name), stored(&input.frame, field)));
            let table = of.lowering.relations[&input.frame].clone();
            let table = project(table, fields.collect())?;
            let key = key.iter().map(|field| {
                let field = of.statement.field(field)?;
                Ok(column(&of.found(input, &field.name)))
            });
            let key = key.collect::<Result<Vec<_>, LowerError>>()?;
            self.plan = LogicalPlanBuilder::from(self.plan.clone())
                .join_with_expr_keys(table, JoinType::Left, (asked, key), None)?
                .build()?;
        }
        Ok(())
    }

    /// What the expressions of the statement can read: the value on each row, or a list with one for each place
    /// that the loop goes over.
    pub fn scope(&self) -> Result<Scope, LowerError> {
        let of = self.of;
        let mut scope = Scope::default();
        if let Some(sparse) = &self.sparse {
            let var = || sparse.var.clone();
            let (list, _) = &sparse.coordinates[0];
            scope.lengths.insert(var(), length(list.clone()));
            if let [(lo, point), (hi, _)] = &sparse.coordinates[..] {
                let ends = [lo.clone(), hi.clone()];
                scope.runs.insert(var(), (ends, point.arrow()));
            }
        }
        for input in &of.statement.inputs {
            for field in input.frame.fields() {
                let name = FieldRef::new(&input.name, &field.name);
                if let [(row, _), (col, _)] = &field.nested[..] {
                    let (Some(row), Some(col), false) =
                        (input.var(row), input.var(col), input.frame.is_value())
                    else {
                        return Err(of.not_built("a tile that is not read at two variables"));
                    };
                    if row == col || self.role(row).is_some() || self.role(col).is_some() {
                        return Err(of.not_built("a part of a tile"));
                    }
                    let tile = (stored(&input.frame, field), [row.clone(), col.clone()]);
                    scope.tiles.insert(name, tile);
                    continue;
                }
                let Some(read) = self.read(input, field)? else {
                    continue;
                };
                // A list on the row says how long the lists over its variable are.
                if let Some(var) = &read.over {
                    let known = scope.lengths.entry(var.clone());
                    known.or_insert_with(|| match self.is_joined(input) {
                        // A list that can be missing was made as long as all are.
                        true if !of.frame.is_optional(&input.name) => {
                            column(&of.found(input, &LENGTH.into()))
                        }
                        _ => length(read.expr.clone()),
                    });
                }
                scope.reads.insert(name, read);
            }
        }
        Ok(scope)
    }

    /// A field of an input at its subscripts. `None` if the statement cannot read it, since it has
    /// none for the field's list.
    fn read(
        &self,
        input: &ScheduledInput,
        field: &ScheduledField,
    ) -> Result<Option<Read>, LowerError> {
        let of = self.of;
        let expr = if input.frame.is_value() {
            of.lowering.value(&input.frame, field)?
        } else if input.lookup().is_some() {
            if !field.nested.is_empty() {
                return Ok(None);
            }
            column(&of.found(input, &field.name))
        } else if self.is_joined(input) {
            self.of_joined(input, field)?
        } else {
            stored(&input.frame, field)
        };
        let role = match &field.nested[..] {
            [] => return Ok(Some(Read { expr, over: None })),
            [(role, _)] => role,
            _ => return Err(of.not_built("a field with three nested variables")),
        };
        let subscript = input.at.get(role);
        if let Some(sparse) = &self.sparse {
            if subscript.is_some() && input.frame.sparse(role).is_some() {
                if field.stored != Stored::Column {
                    return Ok(Some(Read { expr, over: None }));
                }
                let expr = match sparse.met {
                    None => expr,
                    Some(small) => {
                        let is_small = input.name == *small;
                        let of_input = if is_small { "other" } else { "place" };
                        take_places(expr, part(column(RUNS), of_input))
                    }
                };
                let over = Some(sparse.var.clone());
                return Ok(Some(Read { expr, over }));
            }
            if matches!(subscript, Some(ScheduledSubscript::Var(var)) if var == sparse.var) {
                let places = sparse.places.clone();
                let places = places.ok_or_else(|| of.not_built("a list along runs"))?;
                return Ok(Some(Read {
                    expr: take_places(expr, places),
                    over: Some(sparse.var.clone()),
                }));
            }
        }
        // Only a gather takes shared lists.
        let is_shared = self.is_joined(input) && !of.frame.is_optional(&input.name);
        let plain = |list: DfExpr| if is_shared { unshared(list) } else { list };
        Ok(match subscript {
            None | Some(ScheduledSubscript::Lookup(_)) => None,
            Some(ScheduledSubscript::Var(var)) => {
                let expr = plain(expr);
                Some(match self.role(var) {
                    Some(role) => Read {
                        expr: take_place(expr, column(role)),
                        over: None,
                    },
                    None => Read {
                        expr,
                        over: Some(var.clone()),
                    },
                })
            }
            // It holds the numbers, and not where in the list they are.
            Some(ScheduledSubscript::Through(_)) if input.frame.numbered(role).is_some() => {
                let form = "reading lists that number their places through an index field";
                return Err(of.not_built(form));
            }
            Some(ScheduledSubscript::Through(index)) => {
                let through = of.statement.input(&index.input)?;
                let places = self.read(through, of.statement.field(index)?)?;
                places.map(|places| Read {
                    expr: match places.over {
                        Some(_) => take_places(expr, places.expr),
                        None => take_place(plain(expr), places.expr),
                    },
                    over: places.over,
                })
            }
        })
    }

    /// A field of an input that was joined to the rows. Where an optional one has no row it reads as its fill.
    fn of_joined(
        &self,
        input: &ScheduledInput,
        field: &ScheduledField,
    ) -> Result<DfExpr, LowerError> {
        let of = self.of;
        let role = &input.frame.top().last().expect("it has a coordinate").role;
        let coordinate = column(&of.found(input, role));
        let value = match &field.stored {
            Stored::Column => column(&of.found(input, &field.name)),
            Stored::Coordinate => coordinate.clone(),
            Stored::Constant(_) => stored(&input.frame, field),
            Stored::InKey => return Err(of.not_built("a join by a key")),
        };
        if !of.frame.is_optional(&input.name) {
            return Ok(value);
        }
        let (Some(fill), Some(ty)) = (input.frame.fill(&field.name), field.value_type()) else {
            return Err(of.not_built("an index field of a row that can be missing"));
        };
        let fill = literal(ty, fill);
        let (value, fill) = match &field.nested[..] {
            [] => (value, fill),
            // A row that is missing does not say how long its lists are.
            [(role, _)] => {
                let var = input.var(role).ok_or_else(|| {
                    of.not_built("a gather from a list of a row that can be missing")
                })?;
                (unshared(value), array_repeat(fill, of.count(var)?))
            }
            _ => return Err(of.not_built("a join with tiles")),
        };
        Ok(if_else(coordinate.is_not_null(), value, fill))
    }
}

impl Covered {
    /// The places in the lists of a frame that has a row for each strip, for the calls or runs that an input has
    /// of the strip. The input is read at the variable `row` of those lists, or through one that has a point for
    /// each place. That is in order, so the ends of a run are searched for in it.
    pub fn new(
        of: Lines,
        base: &ScheduledInput,
        input: &ScheduledInput,
        row: &Name,
    ) -> Result<Covered, LowerError> {
        const THROUGH: &str = "a branch that is not read through a list";
        let layout = input.frame.layout();
        let ([of_block, _], [(along, coord)]) = (input.frame.top(), &layout.sparse()[..]) else {
            return Err(of.not_built("a branch of what is not in lists for each strip"));
        };
        let numbers = numbers_in(base, row).ok_or_else(|| of.not_built(NOT_NUMBERED))?;
        let (list, ty) = match input.at.get(*along) {
            Some(ScheduledSubscript::Var(var)) if var == row => (numbers, COORDINATE),
            Some(ScheduledSubscript::Through(at)) if at.input == base.name => {
                let field = of.statement.field(at)?;
                let is_over_row =
                    matches!(&field.nested[..], [(role, _)] if base.var(role) == Some(row));
                let (FieldType::Index(ty), true) = (&field.ty, is_over_row) else {
                    return Err(of.not_built(THROUGH));
                };
                (field.name.clone(), index_values(&ty.into))
            }
            _ => return Err(of.not_built(THROUGH)),
        };
        let lists = project(
            of.lowering.relations[&base.frame].clone(),
            vec![
                (LISTED.into(), column(&base.frame.top()[0].role)),
                (PLACES.into(), shared(column(&list), &ty.arrow())),
                (LENGTH.into(), length(column(&list))),
            ],
        )?;
        // A coordinate is a stretch of one.
        let (ends, listed) = match &coord.columns(along)[..] {
            [(place, ty)] => {
                let next = element(0, &ty.arrow()) + int(1);
                let next = zip_map(vec![column(place)], next);
                ([column(place), next], column(place))
            }
            [(lo, _), (hi, _)] => ([column(lo), column(hi)], column(lo)),
            _ => return Err(of.not_built("a branch with a coordinate of several columns")),
        };
        let rows = of.lowering.relations[&input.frame].clone();
        let on = (vec![of_block.role.as_ref()], vec![LISTED]);
        let plan = LogicalPlanBuilder::from(rows).join(lists, JoinType::Inner, on, None)?;
        Ok(Covered {
            plan: plan.build()?,
            ends: ends.map(|end| searchsorted(vec![column(PLACES)], vec![end])),
            count: length(listed),
        })
    }
}
