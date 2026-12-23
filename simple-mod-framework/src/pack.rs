use std::{fs, num::NonZeroU8, path::Path};

use color_eyre::{
	Section, SectionExt,
	eyre::{OptionExt, Result, WrapErr, bail, eyre}
};
use ecow::{EcoString, eco_format};
use fixedbitset::FixedBitSet;
use fn_wrap_err::wrap_err;
use glacier_commons::{
	game::GlacierGame,
	metadata::{ReferenceFlags, ReferenceType, RuntimeID}
};
use indexmap::IndexSet;
use itertools::Itertools;
use petgraph::{
	Direction, Graph,
	algo::{is_cyclic_directed, tarjan_scc},
	graph::NodeIndex,
	visit::{Dfs, DfsPostOrder, EdgeFiltered, EdgeRef}
};
use pico_args::Arguments;
use rayon::iter::{IntoParallelIterator, ParallelIterator};
use regex::Regex;
use rpkg_rs::{
	misc::resource_id::ResourceID,
	resource::{
		package_builder::{PackageBuilder, PackageResourceBuilder},
		pdefs::{
			PackageDefinitionParser, PartitionInfo, bond_parser::BondParser, h2016_parser::H2016Parser,
			hm2_parser::HM2Parser, hm3_parser::HM3Parser
		},
		resource_package::PackageVersion,
		resource_partition::PatchId,
		runtime_resource_id::{PlatformTag, RuntimeResourceID}
	}
};
use simple_mod_framework_core::{
	diagnostics::{Diagnostic, DiagnosticKind, DiagnosticTarget},
	utils::ResultExt,
	world::{Output, Progress, World}
};
use simple_mod_framework_types::{HashMap, HashSet};
use tracing::instrument;

use crate::state::{ResourceState, State};

impl<W: World + Progress + Output> State<W> {
	/// Resolve the partitions that need to be altered based on the current deployment state and the packagedefinition.
	/// Also, patch the packagedefinition to add new partitions where necessary.
	#[wrap_err("Couldn't resolve partitions")]
	#[instrument(skip_all)]
	pub async fn resolve_partitions(&self) -> Result<Vec<(usize, EcoString, Vec<RuntimeID>, Vec<RuntimeID>)>> {
		let spinner = self.world.start_spinner("Resolving", None, "graph")?;

		let mut graph: Graph<(_, Option<NonZeroU8>), _, _, _> = Graph::new();
		let mut nodes: HashMap<RuntimeID, NodeIndex> = HashMap::default();

		{
			for &res in self.deployment.restore_resources.keys() {
				nodes.entry(res).or_insert_with(|| graph.add_node((res, None)));
			}
			for &res in self.game.vanilla_resources.keys() {
				nodes.entry(res).or_insert_with(|| graph.add_node((res, None)));
			}
			for &res in self.deployment.resource_states.keys() {
				nodes.entry(res).or_insert_with(|| graph.add_node((res, None)));
			}
		}

		let n_nodes = graph.node_count();
		let mut vanilla_partitions: Vec<FixedBitSet> =
			vec![FixedBitSet::with_capacity(self.game.game_files.partitions.len()); n_nodes];

		{
			let pdef = match self.game.version {
				GlacierGame::H1 => H2016Parser::parse(self.deployment.package_definition.lock().as_bytes()),
				GlacierGame::H2 => HM2Parser::parse(self.deployment.package_definition.lock().as_bytes()),
				GlacierGame::H3 => HM3Parser::parse(self.deployment.package_definition.lock().as_bytes()),
				GlacierGame::FL => BondParser::parse(self.deployment.package_definition.lock().as_bytes())
			}
			.wrap_err("Couldn't read packagedefinition")?;

			for &res in self.deployment.restore_resources.keys() {
				if let Some((partition, patch_id)) = self.game.deleted_resources.get(&res)
					&& let Some(partition) = self.game.get_partition(partition)
					&& let Some(res_info) = partition.packages[patch_id].resources().get(&self.game.to_rrid(res))
				{
					for (ref_id, flags) in res_info.references() {
						let ref_id = RuntimeID::try_from(ref_id)?;
						if let Some(&ref_node) = nodes.get(&ref_id) {
							graph.add_edge(
								nodes[&res],
								ref_node,
								ReferenceFlags::from_rpkg_rs(*flags, &self.game.languages)
									.ok_or_eyre("Unknown language for reference")?
							);
						}
					}
				}
			}

			for partition in &self.game.game_files.partitions {
				// The index in pdef can differ from game files if a partition is not physically present (e.g. DLC not installed)
				let partition_idx = pdef
					.iter()
					.position(|x| x.id == partition.partition_info().id)
					.expect("Invalid partition");

				for (res, _) in partition.latest_resources() {
					let this = RuntimeID::try_from(res.rrid())?;
					if !self.deployment.resource_states.contains_key(&this) {
						let vanilla = &mut vanilla_partitions[nodes[&this].index()];
						if !vanilla.put(partition_idx) {
							// Only add references for first copy
							for (ref_id, flags) in res.references() {
								let ref_id = RuntimeID::try_from(ref_id)?;
								if let Some(&ref_node) = nodes.get(&ref_id) {
									graph.add_edge(
										nodes[&this],
										ref_node,
										ReferenceFlags::from_rpkg_rs(*flags, &self.game.languages)
											.ok_or_eyre("Unknown language for reference")?
									);
								}
							}
						}
					}
				}
			}

			for (res, states) in &self.deployment.resource_states {
				if let Some((_, state)) = states.lock().await.back() {
					for reference in &state.metadata.references {
						if let Some(&ref_node) = nodes.get(&reference.id) {
							graph.add_edge(nodes[res], ref_node, reference.flags.to_owned());
						}
					}
				}
			}
		}

		self.world.finish_progress(spinner)?;
		let spinner = self.world.start_spinner("Resolving", None, "partitions")?;

		let pdef = {
			let mut package_definition = self.deployment.package_definition.lock();

			let mut new_roots = self
				.deployment
				.new_roots
				.lock()
				.values()
				.flatten()
				.map(|x| x.to_ascii_lowercase())
				.unique()
				.sorted()
				.collect_vec();

			for root in new_roots.clone() {
				let root_id = RuntimeID::try_from(root.parse::<ResourceID>()?.into_rrid_with_platform(
					if self.game.version == GlacierGame::FL { "" } else { "pc" },
					if self.game.version == GlacierGame::FL {
						PlatformTag::Pc
					} else {
						PlatformTag::None
					}
				))?;

				if let Some((partition, _)) = self.game.vanilla_resources.get(&root_id) {
					*package_definition = match self.game.version {
						GlacierGame::H1 => Regex::new(&format!(
							r"## --- (Chunk |DLC)(\d+) +{}\r?\n#(chunk|dlc) patchlevel=(\d+)\r?\n",
							regex::escape(partition.as_str())
						))?
						.replace(
							&package_definition,
							format!("## --- $1$2 {}\r\n#$3 patchlevel=$4\r\n{}\r\n", partition, root)
						),

						GlacierGame::H2 => Regex::new(&format!(
							r"// --- (Chunk|DLC) (\d+) +{}\r?\n@(chunk|dlc) patchlevel=(\d+)\r?\n",
							regex::escape(partition.as_str())
						))?
						.replace(
							&package_definition,
							format!("// --- $1 $2 {}\r\n@$3 patchlevel=$4\r\n{}\r\n", partition, root)
						),

						GlacierGame::H3 | GlacierGame::FL => Regex::new(&format!(
							r"@partition name={} parent=(.*?) type=(.*?) patchlevel=(\d+)\r?\n",
							regex::escape(partition.as_str())
						))?
						.replace(
							&package_definition,
							format!(
								"@partition name={} parent=$1 type=$2 patchlevel=$3\r\n{}\r\n",
								partition, root
							)
						)
					}
					.into();

					new_roots.retain(|x| x != &root);
				}
			}

			if !new_roots.is_empty() {
				let mut new_partitions: Vec<(EcoString, EcoString, Vec<String>)> = vec![];

				match self.game.version {
					GlacierGame::H1 | GlacierGame::H2 => {
						new_partitions.push(("smfpart_modded".into(), "".into(), new_roots));
					}

					GlacierGame::H3 | GlacierGame::FL => {
						let new = new_roots
							.into_par_iter()
							.map(|root| {
								// Choose the best parent based on the max reachable required resources (to minimise porting)
								let mut counts: HashMap<EcoString, usize> = HashMap::default();

								let root_id =
									RuntimeID::try_from(root.parse::<ResourceID>()?.into_rrid_with_platform(
										if self.game.version == GlacierGame::FL { "" } else { "pc" },
										if self.game.version == GlacierGame::FL {
											PlatformTag::Pc
										} else {
											PlatformTag::None
										}
									))?;

								let mut dfs = DfsPostOrder::empty(&graph);
								if let Some(&start) = nodes.get(&root_id) {
									dfs.move_to(start);

									while let Some(node) = dfs.next(&graph) {
										let res = graph.node_weight(node).unwrap().0;

										if let Some((partition, _)) = self.game.vanilla_resources.get(&res) {
											if let Some(count) = counts.get_mut(partition) {
												*count += 1;
											} else {
												counts.insert(partition.to_owned(), 1);
											}
										}
									}
								}

								let parent: EcoString = self.game.game_files.partitions[counts
									.iter()
									.map(|(k, v)| {
										(
											self.game
												.game_files
												.partitions
												.iter()
												.position(|p| {
													p.partition_info().name.as_deref().is_some_and(|x| x == k.as_str())
												})
												.unwrap(),
											v
										)
									})
									.max_by_key(|(k, v)| {
										let mut total = **v;
										let mut partition = self.game.game_files.partitions[*k].partition_info();
										while let Some(parent_id) = &partition.parent {
											partition = self
												.game
												.game_files
												.partitions
												.iter()
												.find(|p| &p.partition_info().id == parent_id)
												.unwrap()
												.partition_info();

											total +=
												counts.get(partition.name.as_deref().unwrap()).copied().unwrap_or(0);
										}
										total
									})
									.map(|(k, _)| k)
									.unwrap_or(0)]
								.partition_info()
								.name
								.as_deref()
								.unwrap()
								.into();

								Ok((parent, root))
							})
							.collect::<Result<Vec<_>>>()?;

						for (parent, root) in new {
							if let Some(existing) = new_partitions
								.iter_mut()
								.find(|(_, existing_parent, _)| *existing_parent == parent)
							{
								existing.2.push(root);
							} else {
								new_partitions.push((eco_format!("smfpart_{parent}_ext"), parent, vec![root]));
							}
						}
					}
				}

				for (name, parent, roots) in new_partitions {
					let header = match self.game.version {
						GlacierGame::H1 => format!(
							"## --- DLC{} {name}\r\n#dlc patchlevel=99\r\n",
							H2016Parser::parse(package_definition.as_bytes())
								.wrap_err("Couldn't read packagedefinition")?
								.len()
								- 1
						),
						GlacierGame::H2 => format!(
							"// --- DLC{} {name}\r\n@dlc patchlevel=99\r\n",
							HM2Parser::parse(package_definition.as_bytes())
								.wrap_err("Couldn't read packagedefinition")?
								.len()
								- 1
						),
						GlacierGame::H3 | GlacierGame::FL => {
							format!("@partition name={name} parent={parent} type=standard patchlevel=99\r\n")
						}
					};
					package_definition.push_str(&header);

					for root in roots {
						package_definition.push_str(&root);
						package_definition.push_str("\r\n");
					}
				}
			}

			match self.game.version {
				GlacierGame::H1 => H2016Parser::parse(package_definition.as_bytes()),
				GlacierGame::H2 => HM2Parser::parse(package_definition.as_bytes()),
				GlacierGame::H3 => HM3Parser::parse(package_definition.as_bytes()),
				GlacierGame::FL => BondParser::parse(package_definition.as_bytes())
			}
			.wrap_err("Couldn't read packagedefinition")?
		};

		let roots = pdef
			.iter()
			.enumerate()
			.map(|(idx, p)| {
				Ok((
					p.name.as_ref().unwrap(),
					p.roots
						.iter()
						.map(|id| {
							RuntimeID::try_from(RuntimeResourceID::from_resource_id_with_platform(
								id,
								if self.game.version == GlacierGame::FL { "" } else { "pc" },
								if self.game.version == GlacierGame::FL {
									PlatformTag::Pc
								} else {
									PlatformTag::None
								}
							))
						})
						.chain(if idx == 0 {
							// Add PRELs as roots of the root partition
							pdef.iter()
								.flat_map(|p| p.roots.iter())
								.map(|r| {
									format!("{}.preload", r.uri().trim_suffix(".entitytemplate"))
										.parse::<ResourceID>()
										.unwrap()
										.into_rrid_with_platform(
											if self.game.version == GlacierGame::FL { "" } else { "pc" },
											if self.game.version == GlacierGame::FL {
												PlatformTag::Pc
											} else {
												PlatformTag::None
											}
										)
								})
								.map(RuntimeID::try_from)
								.collect()
						} else {
							vec![]
						})
						.collect::<Result<Vec<_>, _>>()?
				))
			})
			.collect::<Result<Vec<_>>>()?;

		let roots_set = roots.iter().flat_map(|(_, x)| x).copied().collect::<HashSet<_>>();

		{
			if is_cyclic_directed(&graph) {
				let cycle = tarjan_scc(&graph)
					.into_iter()
					.find(|scc| scc.len() > 1 || graph.neighbors(scc[0]).contains(&scc[0]))
					.unwrap();

				// Sort the cycle
				let mut dfs = Dfs::empty(&graph);
				let mut order = vec![];
				'outer: for root in roots.iter().flat_map(|(_, x)| x) {
					if let Some(&start) = nodes.get(root) {
						dfs.move_to(start);
						while let Some(node) = dfs.next(&graph) {
							if cycle.contains(&node) {
								order.push(node);
								if order.len() == cycle.len() {
									break 'outer;
								}
							}
						}
					}
				}

				let incoming = graph
					.neighbors_directed(order[0], Direction::Incoming)
					.find(|n| !cycle.contains(n));

				return Err(eyre!(
					"A cycle in resource references was detected; this would cause infinite loading screens if allowed"
				))
				.intentional()
				.note(
					"this occurs when a resource references another resource that eventually references the first \
					 resource again, creating a loop"
				)
				.suggestion("this is sometimes caused by incorrect external scene references")
				.section({
					let incoming = graph
						.node_weight(incoming.unwrap_or_else(|| order.remove(0)))
						.unwrap()
						.0;

					let mut s = format!(
						"{}{}",
						incoming,
						if let Some(states) = self.deployment.resource_states.get(&incoming)
							&& let Some((Some(attr), _)) = states.lock().await.back()
						{
							format!(
								" (last modified by {} - {}{})",
								attr.mod_id,
								attr.source,
								attr.script_identifier
									.as_ref()
									.map_or_else(|| "".into(), |x| format!(":{x}"))
							)
						} else {
							"".into()
						}
					);

					for (depth, &node) in order.iter().enumerate() {
						if depth == 0 {
							s.push_str(&format!(
								"\n    ├🠚 {} (first in cycle{})",
								graph.node_weight(node).unwrap().0,
								if let Some(states) =
									self.deployment.resource_states.get(&graph.node_weight(node).unwrap().0)
									&& let Some((Some(attr), _)) = states.lock().await.back()
								{
									format!(
										"; last modified by {} - {}{}",
										attr.mod_id,
										attr.source,
										attr.script_identifier
											.as_ref()
											.map_or_else(|| "".into(), |x| format!(":{x}"))
									)
								} else {
									"".into()
								}
							));
						} else {
							s.push_str(&format!(
								"\n    │   {}⤷ {}{}",
								"    ".repeat(depth - 1),
								graph.node_weight(node).unwrap().0,
								if let Some(states) =
									self.deployment.resource_states.get(&graph.node_weight(node).unwrap().0)
									&& let Some((Some(attr), _)) = states.lock().await.back()
								{
									format!(
										" (last modified by {} - {}{})",
										attr.mod_id,
										attr.source,
										attr.script_identifier
											.as_ref()
											.map_or_else(|| "".into(), |x| format!(":{x}"))
									)
								} else {
									"".into()
								}
							));
						}
					}

					let closing_dashes = if order.len() == 1 { 2 } else { 4 * order.len() - 3 };
					s.push_str(&format!("\n    ╰{}↵", "─".repeat(closing_dashes)));

					s.header("Detected cycle:")
				});
			}
		}

		struct PartitionTree {
			parent: Vec<u8>,
			depth: Vec<u8>,
			tin: Vec<u8>,
			at_tin: Vec<u8>
		}

		impl PartitionTree {
			fn new(pdef: &[PartitionInfo]) -> Self {
				let n = pdef.len();

				assert!(n < i8::MAX as usize, "Too many partitions");

				let by_id = pdef
					.iter()
					.enumerate()
					.map(|(idx, p)| (&p.id, idx as u8))
					.collect::<HashMap<_, _>>();

				// Root is its own parent
				let mut parent = vec![0; n];

				for (idx, p) in pdef.iter().enumerate().skip(1) {
					parent[idx] = by_id[p.parent.as_ref().unwrap()];
				}

				let mut children = vec![Vec::new(); n];

				for (idx, &parent_idx) in parent.iter().enumerate().skip(1) {
					children[parent_idx as usize].push(idx);
				}

				let mut tree = Self {
					parent,
					depth: vec![0; n],
					tin: vec![0; n],
					at_tin: Vec::with_capacity(n)
				};

				// Iterative DFS to calculate preorder numbering and depths
				let mut stack = vec![0];

				while let Some(node) = stack.pop() {
					tree.tin[node] = tree.at_tin.len() as u8;
					tree.at_tin.push(node as u8);

					// Reverse to preserve pdef ordering during traversal
					for &child in children[node].iter().rev() {
						tree.depth[child] = tree.depth[node] + 1;
						stack.push(child);
					}
				}

				tree
			}

			fn lca(&self, mut a: u8, mut b: u8) -> u8 {
				while self.depth[a as usize] > self.depth[b as usize] {
					a = self.parent[a as usize];
				}

				while self.depth[b as usize] > self.depth[a as usize] {
					b = self.parent[b as usize];
				}

				while a != b {
					a = self.parent[a as usize];
					b = self.parent[b as usize];
				}

				a
			}
		}

		let partition_tree = PartitionTree::new(&pdef);

		let vanilla_lca = |idx: usize| -> Option<u8> {
			let mut ones = vanilla_partitions[idx].ones();
			let first = ones.next()?;
			Some(ones.fold(first as u8, |acc, p| partition_tree.lca(acc, p as u8)))
		};

		let mut span_min = vec![u8::MAX; n_nodes];
		let mut span_max = vec![0u8; n_nodes];
		let mut discovery_order: Vec<NodeIndex> = Vec::new();
		for (partition_idx, (_, roots)) in roots.iter().enumerate() {
			let tin = partition_tree.tin[partition_idx] as u8;

			let traversal =
				EdgeFiltered::from_fn(&graph, |edge| edge.weight().reference_type != ReferenceType::Streamed);
			let mut dfs = DfsPostOrder::empty(&traversal);
			for root in roots {
				if let Some(&start) = nodes.get(root) {
					dfs.move_to(start);
					while let Some(node) = dfs.next(&traversal) {
						let idx = node.index();
						if span_min[idx] == u8::MAX {
							discovery_order.push(node);
						}
						span_min[idx] = span_min[idx].min(tin);
						span_max[idx] = span_max[idx].max(tin);
					}
				}
			}
		}

		let mut assignments = vec![None::<u8>; n_nodes];
		for &node in &discovery_order {
			let idx = node.index();
			let a = partition_tree.at_tin[span_min[idx] as usize];
			let b = partition_tree.at_tin[span_max[idx] as usize];
			assignments[idx] = Some(partition_tree.lca(a, b));
		}

		let mut reachable = FixedBitSet::with_capacity(n_nodes);
		let mut dfs = Dfs::empty(&graph);
		for &res in self.deployment.resource_states.keys() {
			dfs.move_to(nodes[&res]);
			while let Some(node) = dfs.next(&graph) {
				reachable.insert(node.index());
			}
		}

		let mut moved = FixedBitSet::with_capacity(n_nodes);
		let mut queue: Vec<NodeIndex> = Vec::new();

		let can_stay = |node: NodeIndex, orig: u8, moved: &FixedBitSet| -> bool {
			graph
				.edges_directed(node, Direction::Incoming)
				.filter(|e| e.weight().reference_type != ReferenceType::Streamed)
				.all(|edge| {
					let si = edge.source().index();
					let ref_part = if moved.contains(si) {
						assignments[si]
					} else {
						vanilla_lca(si).or(assignments[si])
					};
					let Some(ref_part) = ref_part else {
						return true;
					};
					partition_tree.lca(ref_part, orig) == orig
				})
		};

		let mut try_move = |node: NodeIndex, queue: &mut Vec<NodeIndex>| {
			let idx = node.index();
			let Some(orig) = vanilla_lca(idx) else {
				return;
			};
			if orig == 0 || moved.contains(idx) || assignments[idx].is_none() {
				return;
			}
			if can_stay(node, orig, &moved) {
				return;
			}
			moved.insert(idx);
			for edge in graph.edges_directed(node, Direction::Outgoing) {
				if edge.weight().reference_type == ReferenceType::Streamed {
					continue;
				}
				let ti = edge.target().index();
				if let Some(t_orig) = vanilla_lca(ti)
					&& t_orig != 0
					&& !moved.contains(ti)
					&& assignments[ti].is_some()
				{
					queue.push(edge.target());
				}
			}
		};

		for idx in reachable.ones() {
			try_move(NodeIndex::new(idx), &mut queue);
		}
		while let Some(node) = queue.pop() {
			try_move(node, &mut queue);
		}

		let mut by_partition = vec![IndexSet::new(); pdef.len()];
		for &node in &discovery_order {
			let idx = node.index();
			if !reachable.contains(idx) {
				continue;
			}
			let part = if moved.contains(idx) {
				assignments[idx]
			} else {
				vanilla_lca(idx).or(assignments[idx])
			};
			let Some(part) = part else {
				continue;
			};
			by_partition[part as usize].insert(graph.node_weight(node).unwrap().0);
		}

		for (res, mod_id) in self
			.deployment
			.restore_resources
			.iter()
			.filter_map(|(res, mod_id)| mod_id.as_ref().map(|mod_id| (res, mod_id)))
		{
			if !by_partition.iter().any(|p| p.contains(res)) {
				self.world.emit_diagnostic(Diagnostic {
					kind: DiagnosticKind::UnusedRestoreResource { resource: *res },
					target: DiagnosticTarget::Operation {
						mod_id: mod_id.to_owned(),
						source: "manifest.json".into(),
						script_identifier: None
					}
				})?;
			}
		}

		let mut partitions = pdef
			.iter()
			.enumerate()
			.filter_map(|(idx, p)| {
				let resources = std::mem::take(&mut by_partition[idx]);

				if let Some(partition) = self.game.game_files.find_partition(p.id.to_owned()) {
					let mut removed = partition
						.latest_resources()
						.into_iter()
						.map(|(res, _)| RuntimeID::try_from(res.rrid()).unwrap())
						.filter(|r| !resources.contains(r))
						.filter(|r| reachable.contains(nodes[r].index()))
						.collect::<Vec<_>>();

					removed.sort_unstable();

					let added = resources
						.into_iter()
						.filter(|r| {
							!partition.contains(&self.game.to_rrid(*r))
								|| self.deployment.resource_states.contains_key(r)
						})
						.collect::<Vec<_>>();

					if removed.is_empty() && added.is_empty() {
						None
					} else {
						Some((idx, p.name.as_ref().unwrap().into(), added, removed))
					}
				} else {
					Some((
						idx,
						p.name.as_ref().unwrap().into(),
						resources.into_iter().collect(),
						vec![]
					))
				}
			})
			.collect_vec();

		self.world.finish_progress(spinner)?;
		let spinner = self.world.start_spinner("Resolving", None, "weights")?;

		for (_, _, added, _) in partitions.iter_mut().filter(|(_, _, added, _)| !added.is_empty()) {
			fn weight_val(ty: ReferenceType) -> NonZeroU8 {
				match ty {
					ReferenceType::Install => NonZeroU8::new(1).unwrap(),
					ReferenceType::EntityType => NonZeroU8::new(1).unwrap(),
					ReferenceType::Normal => NonZeroU8::new(2).unwrap(),
					ReferenceType::State => NonZeroU8::new(2).unwrap(),
					ReferenceType::Weak => NonZeroU8::new(3).unwrap(),
					ReferenceType::Media => NonZeroU8::new(3).unwrap(),
					ReferenceType::Streamed => NonZeroU8::new(4).unwrap()
				}
			}

			fn assign_weight(
				graph: &mut Graph<(RuntimeID, Option<NonZeroU8>), ReferenceFlags>,
				roots: &HashSet<RuntimeID>,
				node: NodeIndex
			) -> Option<NonZeroU8> {
				if let Some(weight) = graph.node_weight(node).unwrap().1 {
					return Some(weight);
				}

				if roots.contains(&graph.node_weight(node).unwrap().0) {
					let weight = weight_val(ReferenceType::Install);
					graph.node_weight_mut(node).unwrap().1 = Some(weight);
					return Some(weight);
				}

				let incoming = graph
					.edges_directed(node, Direction::Incoming)
					.map(|e| (e.source(), e.weight().reference_type))
					.collect_vec();

				if incoming.is_empty() {
					return None;
				}

				let mut cur_weight = graph.node_weight(node).unwrap().1;
				for (in_node, ref_type) in incoming {
					if let Some(parent_weight) = assign_weight(graph, roots, in_node) {
						let new_weight = parent_weight.max(weight_val(ref_type));
						cur_weight = Some(cur_weight.map_or(new_weight, |w| w.min(new_weight)));
					}
				}
				graph.node_weight_mut(node).unwrap().1 = cur_weight;
				cur_weight
			}

			for &res in &*added {
				assign_weight(&mut graph, &roots_set, nodes[&res]);
			}

			added.sort_by_key(|x| graph.node_weight(nodes[x]).unwrap().1.unwrap());
		}

		self.world.finish_progress(spinner)?;

		if self.config.developer_mode {
			for (res, states) in &self.deployment.resource_states {
				let node = nodes[res];
				if graph.node_weight(node).unwrap().1.is_none()
					&& let Some((last_attr, _)) = states.lock().await.back()
				{
					self.world.emit_diagnostic(Diagnostic {
						kind: DiagnosticKind::UnusedResource { resource: *res },
						target: last_attr
							.as_ref()
							.map_or(DiagnosticTarget::None, |attr| attr.to_diagnostic_target())
					})?;
				}
			}
		}

		Ok(partitions)
	}

	/// Generate and emit RPKGs for all staged resources and ported resources.
	/// Will emit AT the patch level of each partition specified by `partitions`; ensure this is computed from a patched packagedefinition.
	#[wrap_err("Couldn't generate RPKGs")]
	#[instrument(skip_all)]
	pub fn emit_rpkgs(&self, partitions: Vec<(usize, EcoString, Vec<RuntimeID>, Vec<RuntimeID>)>) -> Result<()> {
		let progress = self.world.start_progress("Generating RPKGs", partitions.len() as u64)?;

		let pdef = {
			let package_definition = self.deployment.package_definition.lock();
			match self.game.version {
				GlacierGame::H1 => H2016Parser::parse(package_definition.as_bytes()),
				GlacierGame::H2 => HM2Parser::parse(package_definition.as_bytes()),
				GlacierGame::H3 => HM3Parser::parse(package_definition.as_bytes()),
				GlacierGame::FL => BondParser::parse(package_definition.as_bytes())
			}
			.wrap_err("Couldn't read packagedefinition")?
		};

		partitions
			.into_par_iter()
			.try_for_each(|(partition_idx, partition_name, added, removed)| {
				let _span = tracing::info_span!("Generating package for partition", ?partition_name).entered();

				let spinner =
					self.world
						.start_spinner("Finalising data for", None, &partition_name.replace("smfpart_", ""))?;

				let partition_info = &pdef[partition_idx];

				let builder = {
					let _span = tracing::info_span!("Generating builder").entered();

					let mut builder = if partition_info.patch_level > 0 {
						PackageBuilder::new_with_patch_id(
							partition_info.id.to_owned(),
							PatchId::Patch(partition_info.patch_level),
							self.game.version.into()
						)
					} else {
						PackageBuilder::new_with_patch_id(
							partition_info.id.to_owned(),
							PatchId::Base,
							self.game.version.into()
						)
					};

					builder.with_unneeded_resources(removed.into_iter().map(|id| self.game.to_rrid(id)));

					if Arguments::from_env().contains("--emit-unpacked") {
						let partition_folder = Path::new("unpacked").join(&partition_name);
						fs::create_dir_all(&partition_folder)?;
						for res in &added {
							if let Some(res) = self.deployment.resource_states.get(res) {
								let states = futures::executor::block_on(res.lock());

								if let Some((_, state)) = states.back() {
									fs::write(
										partition_folder.join(format!(
											"{}.{}",
											state.metadata.id.to_hash(),
											state.metadata.resource_type
										)),
										&state.data
									)?;
									fs::write(
										partition_folder.join(format!(
											"{}.{}.metadata.json",
											state.metadata.id.to_hash(),
											state.metadata.resource_type
										)),
										serde_json::to_vec_pretty(&state.metadata)?
									)?;
								}
							}
						}
					}

					builder.with_resources(
						added
							.into_par_iter()
							.map(|id| {
								if let Some(states) = self.deployment.resource_states.get(&id) {
									let (_, res) = futures::executor::block_on(states.lock()).pop_back().unwrap();

									res.into_builder(&self.game)
										.wrap_err_with(|| format!("Couldn't finalise resource {id}"))
								} else if self.game.vanilla_resources.contains_key(&id) {
									let (metadata, data) = self.game.extract(id)?;
									ResourceState { metadata, data }
										.into_builder(&self.game)
										.wrap_err_with(|| format!("Couldn't finalise vanilla resource {id}"))
								} else if let Some((partition, patch_id)) = self.game.deleted_resources.get(&id)
									&& let Some(partition) = self.game.get_partition(partition)
								{
									let rrid = self.game.to_rrid(id);
									let res_info = &partition.packages[patch_id].resources()[&rrid];
									let res_data = partition.packages[patch_id]
										.read_resource(&rrid)
										.wrap_err("Couldn't extract deleted resource from patch")?;

									let mut resource = PackageResourceBuilder::from_memory(
										*res_info.rrid(),
										&res_info.data_type(),
										res_data,
										(res_info.is_compressed() && res_info.size() > 1024).then_some(1),
										res_info.is_scrambled()
									)
									.wrap_err("Couldn't construct resource builder")?;

									resource.with_memory_requirements(
										res_info.system_memory_requirement(),
										res_info.video_memory_requirement()
									);

									resource.with_references(res_info.references());

									Ok(resource)
								} else {
									bail!("Unknown resource {id}")
								}
							})
							.collect::<Result<Vec<_>>>()?
					);

					builder
				};

				self.world.finish_progress(spinner)?;
				let spinner = self.world.start_spinner(
					"Generating package for",
					None,
					&partition_name.replace("smfpart_", "")
				)?;

				{
					let _span = tracing::info_span!("Building RPKG").entered();

					self.world.emit_rpkg(
						(
							partition_info.id.to_owned(),
							if partition_info.patch_level > 0 {
								PatchId::Patch(partition_info.patch_level)
							} else {
								PatchId::Base
							}
						),
						&builder
							.build_to_vec(
								if self.game.version == GlacierGame::H3 || self.game.version == GlacierGame::FL {
									PackageVersion::RPKGv2
								} else {
									PackageVersion::RPKGv1
								}
							)
							.wrap_err_with(|| format!("Couldn't build RPKG for {partition_name}"))?
					)?;
				}

				self.world.finish_progress(spinner)?;
				self.world.advance_progress(progress, 1)?;

				color_eyre::eyre::Ok(())
			})?;

		self.world.finish_progress(progress)?;
		Ok(())
	}
}
