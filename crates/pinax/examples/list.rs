use pinax::{IssuesFilter, Mirror, StateFilter};

fn list(mirror: &Mirror) -> pinax::Result<()> {
    let filter = IssuesFilter {
        state: StateFilter::All,
        status: Some("In Progress".to_owned()),
        limit: Some(50),
        ..IssuesFilter::default()
    };
    for issue in mirror.issues(&filter)?.result {
        println!(
            "#{}  {}  {}/{}",
            issue.number, issue.title, issue.sub_issues_completed, issue.sub_issues_total
        );
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mirror = Mirror::open("github.com", "GravionLabs", "pinax")?;
    list(&mirror)?;
    Ok(())
}
