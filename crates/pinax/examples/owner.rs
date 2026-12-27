use pinax::{Mirror, ReadyFilter, ready_across};

fn ready_of_owner() -> Result<(), Box<dyn std::error::Error>> {
    let mut mirrors = Mirror::all_of("github.com", "GravionLabs")?;
    for mirror in &mut mirrors {
        // By age; a copy that cannot be refreshed is asked as it is.
        if let Err(error) = mirror.refresh_by_age_in(&pinax::sync::System, None, None) {
            eprintln!("{}: {error}", mirror.full_name());
        }
    }
    let answer = ready_across(&mirrors, &ReadyFilter::default());
    println!("as of {:?}", answer.as_of);
    for issue in answer.result {
        println!("{}#{}  {}", issue.repo, issue.item.number, issue.item.title);
    }
    for failed in answer.failed {
        eprintln!("{}: {}", failed.repo, failed.error);
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    ready_of_owner()
}
