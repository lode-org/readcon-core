# A named pipe is opened once. `read_con` hands the path to the C iterator
# (`read_con_file_iterator`). A gzip or zstd pipe used to be probed, closed and
# opened again. The second open of a pipe waits for a new writer, so the call
# never returned. `read_con` is a blocking `ccall`, so each read runs in a
# child Julia process with a timeout, and a writer process feeds the pipe.

function _read_con_from_fifo(source::String; timeout::Float64=90.0)
    mktempdir() do dir
        fifo = joinpath(dir, "pipe.con")
        run(`mkfifo $fifo`)
        counted = joinpath(dir, "count.txt")
        script = "using ReadCon; print(length(read_con(ARGS[1])))"
        julia = Base.julia_cmd()
        project = Base.active_project()
        reader = run(
            pipeline(`$julia --startup-file=no --project=$project -e $script $fifo`; stdout=counted);
            wait=false,
        )
        copy_script = "cat \"\$1\" > \"\$2\""
        writer = run(`sh -c $copy_script sh $source $fifo`; wait=false)
        timed_out = Ref(false)
        timer = Timer(timeout) do _
            if process_running(reader)
                timed_out[] = true
                kill(reader)
            end
        end
        wait(reader)
        close(timer)
        # A reader that exits before it opens the pipe leaves the writer
        # blocked in its own open, so a writer still running is stopped.
        if process_running(writer)
            kill(writer)
        end
        wait(writer)
        count = nothing
        if !timed_out[] && success(reader) && isfile(counted)
            count = tryparse(Int, read(counted, String))
        end
        return (timed_out=timed_out[], count=count)
    end
end

@testset "named pipe input" begin
    needed = ("mkfifo", "gzip", "sh", "cat")
    if !(Sys.isunix() && all(tool -> Sys.which(tool) !== nothing, needed))
        @info "skipping the named pipe tests: they need a Unix shell, mkfifo and gzip"
    else
        plain = joinpath(TEST_DIR, "tiny_multi_cuh2.con")
        mktempdir() do dir
            gzipped = joinpath(dir, "tiny_multi_cuh2.con.gz")
            run(pipeline(`gzip -c $plain`; stdout=gzipped))

            @testset "plain text through a pipe" begin
                result = _read_con_from_fifo(plain)
                @test !result.timed_out
                @test result.count == 2
            end

            @testset "gzip through a pipe" begin
                result = _read_con_from_fifo(gzipped)
                @test !result.timed_out
                @test result.count == 2
            end
        end
    end
end
