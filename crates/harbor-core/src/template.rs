use minijinja::Environment;
use serde::Serialize;

pub fn render_template<S: Serialize>(template_src: &str, ctx: S) -> anyhow::Result<String> {
    let mut env = Environment::new();
    env.add_template("tmpl", template_src)?;
    let tmpl = env.get_template("tmpl")?;
    Ok(tmpl.render(ctx)?)
}
